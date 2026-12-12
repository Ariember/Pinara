#[cfg(windows)]
pub mod windows;

/// Decodes bytes using the host's native ANSI code page on Windows (`CP_ACP`).
pub fn decode_host_ansi(bytes: &[u8]) -> Option<String> {
    #[cfg(windows)]
    {
        windows::decode_ansi_acp(bytes)
    }
    #[cfg(not(windows))]
    {
        std::str::from_utf8(bytes).ok().map(ToOwned::to_owned)
    }
}

/// Losslessly encodes `text` into the host's narrow filesystem code page (`CP_ACP` on Windows,
/// UTF-8 elsewhere) for legacy MinGW CLI tools such as `arm-none-eabi-gdb` MI3.
pub fn encode_host_ansi(text: &str) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        windows::encode_ansi_acp(text)
    }
    #[cfg(not(windows))]
    {
        Some(text.as_bytes().to_vec())
    }
}

/// Decodes external tool output that may mix UTF-8 (e.g. CMake messages or echoed UTF-8 source
/// lines) with Windows ANSI code-page paths (e.g. MinGW `arm-none-eabi-gcc`/`ld` on CP936 Windows).
///
/// Valid UTF-8 lines pass through unmodified; lines with invalid UTF-8 decode each contiguous
/// non-ASCII byte run as UTF-8 when valid, otherwise via the host ANSI code page (`CP_ACP`).
pub fn decode_process_output_mixed(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }

    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.split_inclusive(|&b| b == b'\n') {
        if let Ok(valid_line) = std::str::from_utf8(chunk) {
            out.push_str(valid_line);
            continue;
        }
        decode_mixed_line_into(chunk, &mut out);
    }
    out
}

/// Decodes every line strictly via host ANSI (`CP_ACP`) when possible (falling back to mixed/UTF-8).
/// Used only as a secondary path-resolution candidate when a GBK path happens to be valid UTF-8
/// (e.g. GBK `目录` = `C4 BF C2 BC`, which is also valid UTF-8 `Ŀ¼`).
pub fn decode_process_output_ansi_lines(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.split_inclusive(|&b| b == b'\n') {
        if let Some(decoded) = decode_host_ansi(chunk) {
            out.push_str(&decoded);
        } else {
            decode_mixed_line_into(chunk, &mut out);
        }
    }
    out
}

/// Simultaneous mixed UTF-8/ACP and strict ACP line-by-line decoding bound 1-to-1 per raw `\n` log line (`P2-7`).
#[derive(Debug, Clone, Default)]
pub struct DualDecodedOutput {
    pub mixed: String,
    pub ansi: String,
    /// 1-to-1 `(mixed_line_trimmed_crlf, ansi_line_trimmed_crlf)` for every raw `\n`-delimited line.
    pub line_pairs: Vec<(String, String)>,
}

/// Decodes `bytes` line-by-line into both mixed UTF-8/ACP and strict Windows ACP (`CP_ACP`) while
/// recording the exact 1-to-1 `(mixed_line, ansi_line)` correspondence per raw log line.
pub fn decode_process_output_dual(bytes: &[u8]) -> DualDecodedOutput {
    let mut mixed = String::with_capacity(bytes.len());
    let mut ansi = String::with_capacity(bytes.len());
    let mut line_pairs = Vec::new();

    for chunk in bytes.split_inclusive(|&b| b == b'\n') {
        let mut mixed_line = String::with_capacity(chunk.len());
        if let Ok(valid_line) = std::str::from_utf8(chunk) {
            mixed_line.push_str(valid_line);
        } else {
            decode_mixed_line_into(chunk, &mut mixed_line);
        }

        let ansi_line = if let Some(decoded) = decode_host_ansi(chunk) {
            decoded
        } else {
            mixed_line.clone()
        };

        mixed.push_str(&mixed_line);
        ansi.push_str(&ansi_line);

        let trim_eol = |s: &str| s.trim_end_matches(['\r', '\n']).to_string();
        line_pairs.push((trim_eol(&mixed_line), trim_eol(&ansi_line)));
    }

    DualDecodedOutput {
        mixed,
        ansi,
        line_pairs,
    }
}

/// Recovers missing diagnostic file paths when CP936/GBK path bytes happen to be valid UTF-8
/// (e.g. `目录A\a.c` and `目录B\b.c` reporting errors on the exact same line number) by matching
/// each primary diagnostic strictly to the ANSI candidate parsed from its own raw log line (`P2-7`).
pub fn recover_diagnostics_from_ansi_line_candidates(
    primary: &mut pinara_core::DiagnosticCollection,
    ansi_col: &pinara_core::DiagnosticCollection,
    line_pairs: &[(String, String)],
) {
    let mut pair_cursor = 0usize;
    let mut ansi_cursor = 0usize;

    for diag in &mut primary.items {
        let needs_recovery = (diag.raw_path.is_some() && !diag.path_exists)
            || diag.include_stack.iter().any(|r| !r.path_exists)
            || diag.related.iter().any(|r| !r.path_exists);
        let Some(mixed_head) = diag.raw_lines.first() else {
            continue;
        };

        let found_pair_idx = line_pairs[pair_cursor..]
            .iter()
            .position(|(m, _)| m == mixed_head)
            .map(|rel| pair_cursor + rel)
            .or_else(|| {
                line_pairs[..pair_cursor]
                    .iter()
                    .position(|(m, _)| m == mixed_head)
            });

        let Some(pair_idx) = found_pair_idx else {
            continue;
        };
        if pair_idx >= pair_cursor {
            pair_cursor = pair_idx + 1;
        }
        if !needs_recovery {
            continue;
        }

        let expected_ansi_head = &line_pairs[pair_idx].1;
        let matches_cand = |a: &pinara_core::BuildDiagnostic| -> bool {
            a.raw_lines.first() == Some(expected_ansi_head)
                && a.phase == diag.phase
                && a.severity == diag.severity
                && a.line == diag.line
        };

        let found_ansi_idx = ansi_col.items[ansi_cursor..]
            .iter()
            .position(matches_cand)
            .map(|rel| ansi_cursor + rel)
            .or_else(|| ansi_col.items[..ansi_cursor].iter().position(matches_cand));

        let Some(ansi_idx) = found_ansi_idx else {
            continue;
        };
        if ansi_idx >= ansi_cursor {
            ansi_cursor = ansi_idx + 1;
        }
        let cand = &ansi_col.items[ansi_idx];

        if diag.raw_path.is_some() && !diag.path_exists && cand.path_exists {
            diag.raw_path = cand.raw_path.clone();
            diag.resolved_path = cand.resolved_path.clone();
            diag.path_exists = true;
        }
        for (rel, cand_rel) in diag.include_stack.iter_mut().zip(&cand.include_stack) {
            if !rel.path_exists && cand_rel.path_exists {
                rel.raw_path = cand_rel.raw_path.clone();
                rel.resolved_path = cand_rel.resolved_path.clone();
                rel.path_exists = true;
            }
        }
        for (rel, cand_rel) in diag.related.iter_mut().zip(&cand.related) {
            if !rel.path_exists && cand_rel.path_exists {
                rel.raw_path = cand_rel.raw_path.clone();
                rel.resolved_path = cand_rel.resolved_path.clone();
                rel.path_exists = true;
            }
        }
    }
}

fn decode_mixed_line_into(line: &[u8], out: &mut String) {
    let mut i = 0usize;
    while i < line.len() {
        if line[i] < 0x80 {
            let start = i;
            while i < line.len() && line[i] < 0x80 {
                i += 1;
            }
            if let Ok(ascii) = std::str::from_utf8(&line[start..i]) {
                out.push_str(ascii);
            }
        } else {
            let start = i;
            while i < line.len() && line[i] >= 0x80 {
                i += 1;
            }
            let run = &line[start..i];
            if let Ok(valid_utf8) = std::str::from_utf8(run) {
                out.push_str(valid_utf8);
            } else if let Some(ansi) = decode_host_ansi(run) {
                out.push_str(&ansi);
            } else {
                out.push_str(&String::from_utf8_lossy(run));
            }
        }
    }
}
