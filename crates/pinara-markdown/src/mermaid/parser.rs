//! Pure-Rust, panic-free Mermaid diagram parser supporting 8 diagram families:
//! Flowchart/Graph, Sequence, State, Class, ER, Pie, Mindmap, and Gantt.

use std::collections::HashMap;

use super::ast::{
    ArrowEnd, ClassDiagram, ClassEntity, ClassRelation, EdgeLineStyle, ErAttribute, ErDiagram,
    ErEntity, ErRelation, FlowDirection, FlowEdge, FlowNode, FlowSubgraph, FlowchartDiagram,
    GanttDiagram, GanttTask, GanttTaskStatus, MAX_MERMAID_EDGES, MAX_MERMAID_GANTT_TASKS,
    MAX_MERMAID_NODES, MAX_MERMAID_PIE_SLICES, MAX_MERMAID_SEQUENCE_ITEMS, MermaidDiagram,
    MermaidParseError, MindmapDiagram, MindmapNode, NodeShape, NodeStyleOverride, ParticipantKind,
    PieDiagram, PieSlice, SeqArrowKind, SeqBlockKind, SeqBlockSection, SeqItem, SeqNotePosition,
    SeqParticipant, SequenceDiagram, StateComposite, StateDiagram, StateNode, StateNodeKind,
    StateTransition,
};

/// Parses Mermaid diagram source text into a typed [`MermaidDiagram`] AST.
pub fn parse_mermaid(input: &str) -> Result<MermaidDiagram, MermaidParseError> {
    let text = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let (frontmatter_title, lines) = preprocess_lines(text);

    let Some((first_idx, first_line)) = lines.iter().enumerate().find(|(_, (_, s))| !s.is_empty())
    else {
        return Err(MermaidParseError::Empty);
    };

    let header = first_line.1.as_str();
    let header_line_no = first_line.0;
    let body = &lines[first_idx + 1..];

    let lower = header.to_ascii_lowercase();
    let first_word = header
        .split(|c: char| c.is_whitespace() || c == ';')
        .next()
        .unwrap_or("");
    let first_word_lower = first_word.to_ascii_lowercase();

    if first_word_lower == "flowchart"
        || first_word_lower == "graph"
        || first_word_lower == "flowchart-v2"
        || first_word_lower == "flowchart-elk"
    {
        let mut diag = parse_flowchart(header, header_line_no, body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Flowchart(diag));
    }

    if first_word_lower == "sequencediagram" {
        let mut diag = parse_sequence(body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Sequence(diag));
    }

    if first_word_lower == "statediagram" || first_word_lower == "statediagram-v2" {
        let mut diag = parse_state(body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::State(diag));
    }

    if first_word_lower == "classdiagram" || first_word_lower == "classdiagram-v2" {
        let mut diag = parse_class(body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Class(diag));
    }

    if first_word_lower == "erdiagram" {
        let mut diag = parse_er(body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Er(diag));
    }

    if first_word_lower == "pie" {
        let mut diag = parse_pie(header, body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Pie(diag));
    }

    if first_word_lower == "mindmap" {
        let mut diag = parse_mindmap(text, header_line_no)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Mindmap(diag));
    }

    if first_word_lower == "gantt" {
        let mut diag = parse_gantt(body)?;
        if diag.title.is_none() {
            diag.title = frontmatter_title;
        }
        return Ok(MermaidDiagram::Gantt(diag));
    }

    // Known Mermaid diagram types not yet rendered natively.
    const KNOWN_UNSUPPORTED: &[&str] = &[
        "gitgraph",
        "journey",
        "quadrantchart",
        "requirementdiagram",
        "c4context",
        "c4container",
        "c4component",
        "c4dynamic",
        "c4deployment",
        "timeline",
        "zenuml",
        "sankey-beta",
        "xychart-beta",
        "block-beta",
        "packet-beta",
        "kanban",
        "architecture-beta",
        "radar-beta",
        "treemap-beta",
    ];
    if KNOWN_UNSUPPORTED
        .iter()
        .any(|k| first_word_lower == *k || lower.starts_with(k))
    {
        return Err(MermaidParseError::UnsupportedDiagram {
            diagram_type: first_word.to_string(),
        });
    }

    Err(MermaidParseError::Syntax {
        line: header_line_no,
        message: pinara_core::tr!(
            "editor.markdown.mermaid_unrecognized_header",
            header = first_word
        ),
    })
}

/// Strips optional Mermaid YAML frontmatter (`--- ... ---`), `%%{init: ...}%%` directives,
/// and `%%` line comments (preserving `%%` inside quoted strings).
/// Returns `(optional_title, Vec<(1_based_line_no, trimmed_line)>)`.
fn preprocess_lines(text: &str) -> (Option<String>, Vec<(usize, String)>) {
    let raw_lines: Vec<&str> = text.lines().collect();
    let mut start_idx = 0usize;
    let mut title = None;

    // Optional YAML frontmatter at very top
    if raw_lines.first().is_some_and(|l| l.trim() == "---") {
        for (idx, l) in raw_lines.iter().enumerate().skip(1) {
            let trimmed = l.trim();
            if trimmed == "---" {
                start_idx = idx + 1;
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("title:") {
                let val = unquote_simple(rest.trim());
                if !val.is_empty() {
                    title = Some(val);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(raw_lines.len());
    let mut in_directive = false;

    for (idx, raw) in raw_lines.iter().enumerate().skip(start_idx) {
        let line_no = idx + 1;
        let trimmed = raw.trim();

        if in_directive {
            if let Some(end_pos) = trimmed.find("}%%") {
                in_directive = false;
                let after = strip_comment(trimmed[end_pos + 3..].trim())
                    .trim()
                    .to_string();
                if !after.is_empty() {
                    out.push((line_no, after));
                }
            }
            continue;
        }

        if let Some(dir_start) = trimmed.find("%%{") {
            let before = trimmed[..dir_start].trim();
            if let Some(dir_end) = trimmed[dir_start + 3..].find("}%%") {
                let after = trimmed[dir_start + 3 + dir_end + 3..].trim();
                let combined = format!("{before} {after}").trim().to_string();
                let cleaned = strip_comment(&combined).trim().to_string();
                if !cleaned.is_empty() {
                    out.push((line_no, cleaned));
                }
            } else {
                in_directive = true;
                if !before.is_empty() {
                    out.push((line_no, before.to_string()));
                }
            }
            continue;
        }

        let cleaned = strip_comment(trimmed).trim().to_string();
        if !cleaned.is_empty() {
            out.push((line_no, cleaned));
        }
    }

    (title, out)
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quote = !in_quote;
        } else if !in_quote && bytes[i] == b'%' && i + 1 < bytes.len() && bytes[i + 1] == b'%' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn unquote_simple(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// Cleans HTML `<br>`, `<br/>`, escaped `\n`, markdown backtick strings, and common HTML entities.
pub(crate) fn clean_label(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip outer quotes if balanced
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = s[1..s.len() - 1].to_string();
    }
    // Mermaid markdown string syntax: "`...`"
    if s.len() >= 2 && s.starts_with('`') && s.ends_with('`') {
        s = s[1..s.len() - 1].to_string();
    }
    // Normalize line breaks
    for br in ["<br/>", "<br />", "<br>", "<BR/>", "<BR />", "<BR>", "\\n"] {
        s = s.replace(br, "\n");
    }
    // Common HTML entities
    s = s
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("#quot;", "\"")
        .replace("#39;", "'")
        .replace("#lt;", "<")
        .replace("#gt;", ">")
        .replace("#amp;", "&");
    // Collapse trailing whitespace per line
    s.lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Splits statements by `;` outside quotes and brackets/braces/parens.
fn split_statements(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quote = false;
    let mut depth_sq = 0i32;
    let mut depth_paren = 0i32;
    let mut depth_brace = 0i32;
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quote = !in_quote;
        } else if !in_quote {
            match b {
                b'[' => depth_sq += 1,
                b']' => depth_sq = (depth_sq - 1).max(0),
                b'(' => depth_paren += 1,
                b')' => depth_paren = (depth_paren - 1).max(0),
                b'{' => depth_brace += 1,
                b'}' => depth_brace = (depth_brace - 1).max(0),
                b';' if depth_sq == 0 && depth_paren == 0 && depth_brace == 0 => {
                    let piece = line[start..i].trim();
                    if !piece.is_empty() {
                        out.push(piece.to_string());
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// Parses CSS hex `#RGB` / `#RRGGBB` or common color names into `0xRRGGBB`.
fn parse_css_color(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_end_matches(';').trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            return u32::from_str_radix(hex, 16).ok();
        }
        if hex.len() == 3 {
            let r = u32::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u32::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u32::from_str_radix(&hex[2..3], 16).ok()?;
            return Some((r * 17) << 16 | (g * 17) << 8 | (b * 17));
        }
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .or_else(|| s.strip_prefix("rgba("))
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() >= 3 {
            let r: u32 = parts[0].trim().parse().ok()?;
            let g: u32 = parts[1].trim().parse().ok()?;
            let b: u32 = parts[2].trim().parse().ok()?;
            return Some(((r & 0xFF) << 16) | ((g & 0xFF) << 8) | (b & 0xFF));
        }
    }
    match s.to_ascii_lowercase().as_str() {
        "white" => Some(0xFFFFFF),
        "black" => Some(0x111827),
        "red" => Some(0xEF4444),
        "green" => Some(0x10B981),
        "blue" => Some(0x3B82F6),
        "yellow" => Some(0xF59E0B),
        "orange" => Some(0xF97316),
        "purple" | "violet" => Some(0x8B5CF6),
        "teal" | "cyan" => Some(0x14B8A6),
        "pink" => Some(0xEC4899),
        "gray" | "grey" => Some(0x64748B),
        "lightgray" | "lightgrey" => Some(0xE2E8F0),
        _ => None,
    }
}

fn parse_style_properties(raw: &str) -> NodeStyleOverride {
    let mut style = NodeStyleOverride::default();
    for part in raw.split(',') {
        let Some((k, v)) = part.split_once(':') else {
            continue;
        };
        let val = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "fill" | "background" | "background-color" => {
                if let Some(c) = parse_css_color(val) {
                    style.fill = Some(c);
                }
            }
            "stroke" | "border-color" => {
                if let Some(c) = parse_css_color(val) {
                    style.stroke = Some(c);
                }
            }
            "color" => {
                if let Some(c) = parse_css_color(val) {
                    style.text_color = Some(c);
                }
            }
            "stroke-width" => {
                if let Ok(w) = val.trim_end_matches("px").trim().parse::<f32>() {
                    style.stroke_width = Some(w.clamp(0.5, 6.0));
                }
            }
            _ => {}
        }
    }
    style
}

// ============================================================================
// 1. Flowchart / Graph Parser
// ============================================================================

struct FlowBuilder {
    diagram: FlowchartDiagram,
    node_index: HashMap<String, usize>,
    subgraph_index: HashMap<String, usize>,
    subgraph_stack: Vec<usize>,
    class_defs: HashMap<String, NodeStyleOverride>,
    node_classes: Vec<(String, String)>,
    explicit_styles: Vec<(String, NodeStyleOverride)>,
}

impl FlowBuilder {
    fn new(direction: FlowDirection) -> Self {
        Self {
            diagram: FlowchartDiagram {
                direction,
                ..Default::default()
            },
            node_index: HashMap::new(),
            subgraph_index: HashMap::new(),
            subgraph_stack: Vec::new(),
            class_defs: HashMap::new(),
            node_classes: Vec::new(),
            explicit_styles: Vec::new(),
        }
    }

    fn ensure_node(
        &mut self,
        id: &str,
        explicit_label: Option<String>,
        explicit_shape: Option<NodeShape>,
        class_name: Option<String>,
    ) -> Result<String, MermaidParseError> {
        let clean_id = id.trim().to_string();
        let current_sg = self.subgraph_stack.last().copied();

        if let Some(&idx) = self.node_index.get(&clean_id) {
            let node = &mut self.diagram.nodes[idx];
            if let Some(lbl) = explicit_label {
                node.label = lbl;
            }
            if let Some(sh) = explicit_shape {
                node.shape = sh;
            }
            if node.subgraph.is_none() && current_sg.is_some() {
                node.subgraph = current_sg;
            }
        } else {
            if self.diagram.nodes.len() >= MAX_MERMAID_NODES {
                return Err(MermaidParseError::TooLarge {
                    message: pinara_core::tr!(
                        "editor.markdown.mermaid_flowchart_too_many_nodes",
                        max = MAX_MERMAID_NODES
                    ),
                });
            }
            let idx = self.diagram.nodes.len();
            self.diagram.nodes.push(FlowNode {
                id: clean_id.clone(),
                label: explicit_label.unwrap_or_else(|| clean_id.clone()),
                shape: explicit_shape.unwrap_or(NodeShape::Rect),
                subgraph: current_sg,
                style: NodeStyleOverride::default(),
            });
            self.node_index.insert(clean_id.clone(), idx);
        }

        if let Some(cls) = class_name {
            self.node_classes.push((clean_id.clone(), cls));
        }
        Ok(clean_id)
    }

    fn push_edge(&mut self, edge: FlowEdge) -> Result<(), MermaidParseError> {
        if self.diagram.edges.len() >= MAX_MERMAID_EDGES {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_flowchart_too_many_edges",
                    max = MAX_MERMAID_EDGES
                ),
            });
        }
        self.diagram.edges.push(edge);
        Ok(())
    }

    fn finish(mut self) -> FlowchartDiagram {
        for (node_id, cls) in self.node_classes {
            if let Some(def) = self.class_defs.get(&cls) {
                if let Some(&idx) = self.node_index.get(&node_id) {
                    self.diagram.nodes[idx].style.merge_from(def);
                } else if let Some(&sg_idx) = self.subgraph_index.get(&node_id) {
                    self.diagram.subgraphs[sg_idx].style.merge_from(def);
                }
            }
        }
        for (target_id, st) in self.explicit_styles {
            if let Some(&idx) = self.node_index.get(&target_id) {
                self.diagram.nodes[idx].style.merge_from(&st);
            } else if let Some(&sg_idx) = self.subgraph_index.get(&target_id) {
                self.diagram.subgraphs[sg_idx].style.merge_from(&st);
            }
        }
        self.diagram
    }
}

fn parse_flowchart(
    header: &str,
    header_line_no: usize,
    body: &[(usize, String)],
) -> Result<FlowchartDiagram, MermaidParseError> {
    let header_stmts = split_statements(header);
    let first_stmt = header_stmts.first().map(String::as_str).unwrap_or(header);
    let mut parts = first_stmt.split_whitespace();
    let _kw = parts.next();
    let direction = parts
        .next()
        .and_then(FlowDirection::parse)
        .unwrap_or(FlowDirection::TB);

    let mut builder = FlowBuilder::new(direction);

    // Handle any inline statements after semicolon on header line, e.g. `graph LR; A-->B`
    for stmt in header_stmts.iter().skip(1) {
        parse_flowchart_statement(stmt, header_line_no, &mut builder)?;
    }

    for &(line_no, ref line) in body {
        for stmt in split_statements(line) {
            parse_flowchart_statement(&stmt, line_no, &mut builder)?;
        }
    }

    let diag = builder.finish();
    if diag.nodes.is_empty() && diag.subgraphs.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: header_line_no,
            message: pinara_core::tr!("editor.markdown.mermaid_flowchart_empty").to_string(),
        });
    }
    Ok(diag)
}

fn parse_flowchart_statement(
    stmt: &str,
    line_no: usize,
    b: &mut FlowBuilder,
) -> Result<(), MermaidParseError> {
    let s = stmt.trim();
    if s.is_empty() {
        return Ok(());
    }
    let lower = s.to_ascii_lowercase();

    if lower == "end" {
        b.subgraph_stack.pop();
        return Ok(());
    }

    if let Some(rest) = strip_keyword_ci(s, "subgraph") {
        let (sg_id, sg_title) = parse_subgraph_header(rest, b.diagram.subgraphs.len());
        let parent = b.subgraph_stack.last().copied();
        let idx = b.diagram.subgraphs.len();
        b.diagram.subgraphs.push(FlowSubgraph {
            id: sg_id.clone(),
            title: sg_title,
            parent,
            direction: None,
            style: NodeStyleOverride::default(),
        });
        b.subgraph_index.insert(sg_id, idx);
        b.subgraph_stack.push(idx);
        return Ok(());
    }

    if let Some(rest) = strip_keyword_ci(s, "direction") {
        if let Some(dir) = FlowDirection::parse(rest) {
            if let Some(&sg_idx) = b.subgraph_stack.last() {
                b.diagram.subgraphs[sg_idx].direction = Some(dir);
            } else {
                b.diagram.direction = dir;
            }
        }
        return Ok(());
    }

    if let Some(rest) = strip_keyword_ci(s, "classdef") {
        let mut iter = rest.splitn(2, char::is_whitespace);
        if let (Some(cls_name), Some(props)) = (iter.next(), iter.next()) {
            let st = parse_style_properties(props);
            b.class_defs.insert(cls_name.trim().to_string(), st);
        }
        return Ok(());
    }

    if let Some(rest) = strip_keyword_ci(s, "class") {
        let mut iter = rest.splitn(2, char::is_whitespace);
        if let (Some(nodes_csv), Some(cls_name)) = (iter.next(), iter.next()) {
            let cls = cls_name.trim().to_string();
            for id in nodes_csv.split(',') {
                let id = id.trim();
                if !id.is_empty() {
                    b.node_classes.push((id.to_string(), cls.clone()));
                }
            }
        }
        return Ok(());
    }

    if let Some(rest) = strip_keyword_ci(s, "style") {
        let mut iter = rest.splitn(2, char::is_whitespace);
        if let (Some(target), Some(props)) = (iter.next(), iter.next()) {
            let st = parse_style_properties(props);
            b.explicit_styles.push((target.trim().to_string(), st));
        }
        return Ok(());
    }

    if strip_keyword_ci(s, "linkstyle").is_some()
        || strip_keyword_ci(s, "click").is_some()
        || strip_keyword_ci(s, "accTitle").is_some()
        || strip_keyword_ci(s, "accDescr").is_some()
    {
        return Ok(());
    }

    if let Some(rest) = strip_keyword_ci(s, "title") {
        let t = clean_label(rest.trim_start_matches(':'));
        if !t.is_empty() {
            b.diagram.title = Some(t);
        }
        return Ok(());
    }

    parse_flowchart_chain(s, line_no, b)
}

fn strip_keyword_ci<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    if s.len() < kw.len() {
        return None;
    }
    let prefix = s.get(..kw.len())?;
    if !prefix.eq_ignore_ascii_case(kw) {
        return None;
    }
    let rest = &s[kw.len()..];
    if rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with(':') {
        Some(rest.trim())
    } else {
        None
    }
}

fn parse_subgraph_header(raw: &str, idx: usize) -> (String, String) {
    let r = raw.trim();
    if r.is_empty() {
        return (format!("subgraph_{idx}"), String::new());
    }
    // Pattern: `id [Title text]` or `id["Title"]`
    if let Some(bracket_pos) = r.find('[')
        && r.ends_with(']')
    {
        let id_part = r[..bracket_pos].trim();
        let title_part = clean_label(&r[bracket_pos + 1..r.len() - 1]);
        let id = if id_part.is_empty() {
            format!("subgraph_{idx}")
        } else {
            id_part.to_string()
        };
        return (id, title_part);
    }
    // Pattern: `"Title text"`
    if r.starts_with('"') && r.ends_with('"') && r.len() >= 2 {
        let title = clean_label(r);
        return (format!("subgraph_{idx}"), title);
    }
    // Pattern: `id Title` or just `Title`
    let title = clean_label(r);
    let id = r.split_whitespace().next().unwrap_or("sg").to_string();
    (id, title)
}

#[derive(Debug, Clone)]
struct ParsedEdgeOp {
    line_style: EdgeLineStyle,
    start_arrow: ArrowEnd,
    end_arrow: ArrowEnd,
    label: Option<String>,
}

/// Parses a single flowchart chain: `A & B -->|label| C[Box] -.-> D`.
fn parse_flowchart_chain(
    s: &str,
    line_no: usize,
    b: &mut FlowBuilder,
) -> Result<(), MermaidParseError> {
    let mut pos = 0usize;
    skip_ws(s, &mut pos);
    if pos >= s.len() {
        return Ok(());
    }

    let mut current_group = parse_node_group(s, &mut pos, b)?;
    if current_group.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: line_no,
            message: pinara_core::tr!(
                "editor.markdown.mermaid_flowchart_parse_stmt",
                stmt = &s[pos..]
            ),
        });
    }

    loop {
        skip_ws(s, &mut pos);
        if pos >= s.len() {
            break;
        }
        let Some(edge_op) = try_parse_flow_edge_op(s, &mut pos) else {
            break;
        };
        skip_ws(s, &mut pos);
        let next_group = parse_node_group(s, &mut pos, b)?;
        if next_group.is_empty() {
            return Err(MermaidParseError::Syntax {
                line: line_no,
                message: pinara_core::tr!("editor.markdown.mermaid_flowchart_missing_target")
                    .to_string(),
            });
        }
        for from_id in &current_group {
            for to_id in &next_group {
                b.push_edge(FlowEdge {
                    from: from_id.clone(),
                    to: to_id.clone(),
                    label: edge_op.label.clone(),
                    line_style: edge_op.line_style,
                    start_arrow: edge_op.start_arrow,
                    end_arrow: edge_op.end_arrow,
                })?;
            }
        }
        current_group = next_group;
    }

    Ok(())
}

fn skip_ws(s: &str, pos: &mut usize) {
    while *pos < s.len() {
        let ch = s[*pos..].chars().next().unwrap();
        if ch.is_whitespace() {
            *pos += ch.len_utf8();
        } else {
            break;
        }
    }
}

/// Parses `Node1 & Node2 & ...` separated by `&`.
fn parse_node_group(
    s: &str,
    pos: &mut usize,
    b: &mut FlowBuilder,
) -> Result<Vec<String>, MermaidParseError> {
    let mut ids = Vec::new();
    loop {
        skip_ws(s, pos);
        let Some(id) = try_parse_flow_node(s, pos, b)? else {
            break;
        };
        ids.push(id);
        let save = *pos;
        skip_ws(s, pos);
        if s[*pos..].starts_with('&') {
            *pos += 1;
        } else {
            *pos = save;
            break;
        }
    }
    Ok(ids)
}

fn is_flow_id_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | ':')
}

/// Parses a single node expression like `GUI["weftleaf.exe"]:::primary` or bare `Editor`.
fn try_parse_flow_node(
    s: &str,
    pos: &mut usize,
    b: &mut FlowBuilder,
) -> Result<Option<String>, MermaidParseError> {
    skip_ws(s, pos);
    if *pos >= s.len() {
        return Ok(None);
    }

    let start = *pos;
    // Scan node identifier, stopping before edge operators (`-->`, `---`, `-.`, `==`, `<--`, `o--`, `x--`)
    // and shape openers (`[`, `(`, `{`, `>`), and inline class `:::`.
    let mut id_end = start;
    while id_end < s.len() {
        let rest = &s[id_end..];
        if rest.starts_with(":::")
            || rest.starts_with("-->")
            || rest.starts_with("---")
            || rest.starts_with("-.")
            || rest.starts_with("==")
            || rest.starts_with("~~~")
            || rest.starts_with("-- ")
            || rest.starts_with("--\"")
            || rest.starts_with("--o")
            || rest.starts_with("--x")
        {
            break;
        }
        let ch = rest.chars().next().unwrap();
        if ch.is_whitespace() || matches!(ch, '[' | '(' | '{' | '>' | '<' | '&' | '|' | ';') {
            break;
        }
        if !is_flow_id_char(ch) {
            break;
        }
        id_end += ch.len_utf8();
    }

    if id_end == start {
        return Ok(None);
    }

    let raw_id = &s[start..id_end];
    *pos = id_end;

    // Optional shape + label immediately following ID (without whitespace)
    let (explicit_shape, explicit_label) = try_parse_node_shape(s, pos);

    // Optional `:::className`
    let class_name = if s[*pos..].starts_with(":::") {
        *pos += 3;
        let cs = *pos;
        while *pos < s.len() {
            let ch = s[*pos..].chars().next().unwrap();
            if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                *pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if *pos > cs {
            Some(s[cs..*pos].to_string())
        } else {
            None
        }
    } else {
        None
    };

    let id = b.ensure_node(raw_id, explicit_label, explicit_shape, class_name)?;
    Ok(Some(id))
}

fn try_parse_node_shape(s: &str, pos: &mut usize) -> (Option<NodeShape>, Option<String>) {
    let rest = &s[*pos..];
    // Order longest delimiters first!
    let specs: &[(&str, &str, NodeShape)] = &[
        ("(((", ")))", NodeShape::DoubleCircle),
        ("((", "))", NodeShape::Circle),
        ("([", "])", NodeShape::Stadium),
        ("[[", "]]", NodeShape::Subroutine),
        ("[(", ")]", NodeShape::Cylinder),
        ("{{", "}}", NodeShape::Hexagon),
        ("[/", "/]", NodeShape::Parallelogram),
        ("[\\", "\\]", NodeShape::ParallelogramAlt),
        ("[/", "\\]", NodeShape::Trapezoid),
        ("[\\", "/]", NodeShape::TrapezoidAlt),
        ("[", "]", NodeShape::Rect),
        ("(", ")", NodeShape::Rounded),
        ("{", "}", NodeShape::Diamond),
        (">", "]", NodeShape::Asymmetric),
    ];

    for &(open, close, shape) in specs {
        if let Some(after_open) = rest.strip_prefix(open)
            && let Some(inner_len) = find_closing_delim(after_open, open, close)
        {
            let inner = &after_open[..inner_len];
            *pos += open.len() + inner_len + close.len();
            return (Some(shape), Some(clean_label(inner)));
        }
    }

    (None, None)
}

/// Finds the byte offset of `close` inside `s`, respecting quoted strings and nested brackets.
fn find_closing_delim(s: &str, open: &str, close: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut in_quote = false;
    let mut depth = 0i32;
    let open_char = open.chars().next().unwrap_or('[');
    let close_char = close.chars().last().unwrap_or(']');

    for (i, ch) in s.char_indices() {
        if ch == '"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quote = !in_quote;
            continue;
        }
        if !in_quote {
            if depth == 0 && s[i..].starts_with(close) {
                return Some(i);
            }
            if open.len() == 1 && close.len() == 1 && open_char != close_char {
                if ch == open_char {
                    depth += 1;
                } else if ch == close_char {
                    depth -= 1;
                }
            }
        }
    }
    None
}

/// Parses flowchart edge operators:
/// - `-->`, `--->`, `---`, `<-->`, `--o`, `--x`, `o--o`, `x--x`
/// - `-.->`, `-.-`, `<-.->`
/// - `==>`, `===`, `<==>`
/// - `~~~`
/// - Inline labels: `A -- label --> B`, `A -. label .-> B`, `A == label ==> B`
/// - Pipe labels: `A -->|label| B`
fn try_parse_flow_edge_op(s: &str, pos: &mut usize) -> Option<ParsedEdgeOp> {
    let rest = &s[*pos..];
    if rest.is_empty() {
        return None;
    }

    // 1. Inline-label forms:
    //    `-- text -->` / `-- text ---`
    //    `-. text .->` / `-. text .-`
    //    `== text ==>` / `== text ===`
    if let Some(after) = rest.strip_prefix("--")
        && !after.starts_with('-')
        && !after.starts_with('>')
        && !after.starts_with('o')
        && !after.starts_with('x')
        && (after.starts_with(char::is_whitespace) || after.starts_with('"'))
    {
        for (end_tok, end_arrow) in [
            ("-->", ArrowEnd::Arrow),
            ("---", ArrowEnd::None),
            ("--o", ArrowEnd::Circle),
            ("--x", ArrowEnd::Cross),
        ] {
            if let Some(end_idx) = find_outside_quotes(after, end_tok) {
                let lbl = clean_label(&after[..end_idx]);
                *pos += 2 + end_idx + end_tok.len();
                return Some(ParsedEdgeOp {
                    line_style: EdgeLineStyle::Solid,
                    start_arrow: ArrowEnd::None,
                    end_arrow,
                    label: (!lbl.is_empty()).then_some(lbl),
                });
            }
        }
    }

    if let Some(after) = rest.strip_prefix("-.")
        && !after.starts_with('-')
        && !after.starts_with('>')
        && (after.starts_with(char::is_whitespace) || after.starts_with('"'))
    {
        for (end_tok, end_arrow) in [(".->", ArrowEnd::Arrow), (".-", ArrowEnd::None)] {
            if let Some(end_idx) = find_outside_quotes(after, end_tok) {
                let lbl = clean_label(&after[..end_idx]);
                *pos += 2 + end_idx + end_tok.len();
                return Some(ParsedEdgeOp {
                    line_style: EdgeLineStyle::Dotted,
                    start_arrow: ArrowEnd::None,
                    end_arrow,
                    label: (!lbl.is_empty()).then_some(lbl),
                });
            }
        }
    }

    if let Some(after) = rest.strip_prefix("==")
        && !after.starts_with('=')
        && !after.starts_with('>')
        && (after.starts_with(char::is_whitespace) || after.starts_with('"'))
    {
        for (end_tok, end_arrow) in [("==>", ArrowEnd::Arrow), ("===", ArrowEnd::None)] {
            if let Some(end_idx) = find_outside_quotes(after, end_tok) {
                let lbl = clean_label(&after[..end_idx]);
                *pos += 2 + end_idx + end_tok.len();
                return Some(ParsedEdgeOp {
                    line_style: EdgeLineStyle::Thick,
                    start_arrow: ArrowEnd::None,
                    end_arrow,
                    label: (!lbl.is_empty()).then_some(lbl),
                });
            }
        }
    }

    // 2. Standard arrow token scan
    let mut cur = 0usize;
    let bytes = rest.as_bytes();

    // Optional start marker `<`, `o`, `x`
    let start_arrow = if bytes[cur] == b'<' {
        cur += 1;
        ArrowEnd::Arrow
    } else if bytes[cur] == b'o'
        && rest
            .get(1..3)
            .is_some_and(|p| p == "--" || p == "-." || p == "==")
    {
        cur += 1;
        ArrowEnd::Circle
    } else if bytes[cur] == b'x'
        && rest
            .get(1..3)
            .is_some_and(|p| p == "--" || p == "-." || p == "==")
    {
        cur += 1;
        ArrowEnd::Cross
    } else {
        ArrowEnd::None
    };

    if cur >= bytes.len() {
        return None;
    }

    // Scan shaft: `~~~`, `===`, `-.`, or `---`
    let shaft_start = cur;
    let line_style = if rest[cur..].starts_with("~~~") {
        while cur < bytes.len() && bytes[cur] == b'~' {
            cur += 1;
        }
        EdgeLineStyle::Invisible
    } else if rest[cur..].starts_with("==") {
        while cur < bytes.len() && bytes[cur] == b'=' {
            cur += 1;
        }
        EdgeLineStyle::Thick
    } else if rest[cur..].starts_with("-.") {
        while cur < bytes.len() && (bytes[cur] == b'-' || bytes[cur] == b'.') {
            cur += 1;
        }
        EdgeLineStyle::Dotted
    } else if rest[cur..].starts_with("--") {
        while cur < bytes.len() && bytes[cur] == b'-' {
            cur += 1;
        }
        EdgeLineStyle::Solid
    } else {
        return None;
    };

    let shaft_len = cur - shaft_start;
    if shaft_len < 2 {
        return None;
    }

    // Optional end marker `>`, `o`, `x`
    let end_arrow = if cur < bytes.len() && bytes[cur] == b'>' {
        cur += 1;
        ArrowEnd::Arrow
    } else if cur < bytes.len()
        && bytes[cur] == b'o'
        && (cur + 1 == bytes.len()
            || bytes[cur + 1].is_ascii_whitespace()
            || bytes[cur + 1] == b'|')
    {
        cur += 1;
        ArrowEnd::Circle
    } else if cur < bytes.len()
        && bytes[cur] == b'x'
        && (cur + 1 == bytes.len()
            || bytes[cur + 1].is_ascii_whitespace()
            || bytes[cur + 1] == b'|')
    {
        cur += 1;
        ArrowEnd::Cross
    } else {
        // Must have at least 3 dashes (`---`) or `===` or `-.-` or `~~~` if no arrowhead
        if line_style == EdgeLineStyle::Solid && start_arrow == ArrowEnd::None && shaft_len < 3 {
            return None;
        }
        ArrowEnd::None
    };

    *pos += cur;

    // Optional `|label|` immediately after arrow (allowing optional spaces before `|`)
    let save = *pos;
    skip_ws(s, pos);
    let mut label = None;
    if s[*pos..].starts_with('|') {
        let after_pipe = &s[*pos + 1..];
        if let Some(end_pipe) = find_outside_quotes(after_pipe, "|") {
            let lbl = clean_label(&after_pipe[..end_pipe]);
            *pos += 1 + end_pipe + 1;
            if !lbl.is_empty() {
                label = Some(lbl);
            }
        } else {
            *pos = save;
        }
    } else {
        *pos = save;
    }

    Some(ParsedEdgeOp {
        line_style,
        start_arrow,
        end_arrow,
        label,
    })
}

fn find_outside_quotes(s: &str, needle: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut in_quote = false;
    for (i, ch) in s.char_indices() {
        if ch == '"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quote = !in_quote;
            continue;
        }
        if !in_quote && s[i..].starts_with(needle) {
            return Some(i);
        }
    }
    None
}

// ============================================================================
// 2. Sequence Diagram Parser
// ============================================================================

struct SeqBlockFrame {
    kind: SeqBlockKind,
    tint_rgb: Option<u32>,
    sections: Vec<SeqBlockSection>,
}

fn parse_sequence(body: &[(usize, String)]) -> Result<SequenceDiagram, MermaidParseError> {
    let mut diag = SequenceDiagram::default();
    let mut part_idx: HashMap<String, usize> = HashMap::new();
    let mut stack: Vec<SeqBlockFrame> = Vec::new();
    let mut item_count = 0usize;

    let ensure_participant = |diag: &mut SequenceDiagram,
                              map: &mut HashMap<String, usize>,
                              id: &str,
                              label: Option<String>,
                              kind: Option<ParticipantKind>|
     -> Result<usize, MermaidParseError> {
        let clean_id = id.trim().to_string();
        if let Some(&idx) = map.get(&clean_id) {
            if let Some(l) = label {
                diag.participants[idx].label = l;
            }
            if let Some(k) = kind {
                diag.participants[idx].kind = k;
            }
            return Ok(idx);
        }
        if diag.participants.len() >= 48 {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_sequence_too_many_participants",
                    max = 48
                ),
            });
        }
        let idx = diag.participants.len();
        diag.participants.push(SeqParticipant {
            id: clean_id.clone(),
            label: label.unwrap_or_else(|| clean_id.clone()),
            kind: kind.unwrap_or(ParticipantKind::Participant),
        });
        map.insert(clean_id, idx);
        Ok(idx)
    };

    let push_item = |item: SeqItem,
                     diag: &mut SequenceDiagram,
                     stack: &mut [SeqBlockFrame],
                     count: &mut usize|
     -> Result<(), MermaidParseError> {
        *count += 1;
        if *count > MAX_MERMAID_SEQUENCE_ITEMS {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_sequence_too_many_items",
                    max = MAX_MERMAID_SEQUENCE_ITEMS
                ),
            });
        }
        if let Some(top) = stack.last_mut()
            && let Some(sec) = top.sections.last_mut()
        {
            sec.items.push(item);
        } else {
            diag.items.push(item);
        }
        Ok(())
    };

    for &(_line_no, ref line) in body {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        let lower = s.to_ascii_lowercase();

        if lower == "autonumber" {
            diag.autonumber = true;
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "title") {
            let t = clean_label(rest.trim_start_matches(':'));
            if !t.is_empty() {
                diag.title = Some(t);
            }
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "participant") {
            let (id, label) = parse_participant_decl(rest);
            if !id.is_empty() {
                ensure_participant(
                    &mut diag,
                    &mut part_idx,
                    &id,
                    label,
                    Some(ParticipantKind::Participant),
                )?;
            }
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "actor") {
            let (id, label) = parse_participant_decl(rest);
            if !id.is_empty() {
                ensure_participant(
                    &mut diag,
                    &mut part_idx,
                    &id,
                    label,
                    Some(ParticipantKind::Actor),
                )?;
            }
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "activate") {
            let idx = ensure_participant(&mut diag, &mut part_idx, rest, None, None)?;
            push_item(
                SeqItem::Activate(idx),
                &mut diag,
                &mut stack,
                &mut item_count,
            )?;
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "deactivate") {
            let idx = ensure_participant(&mut diag, &mut part_idx, rest, None, None)?;
            push_item(
                SeqItem::Deactivate(idx),
                &mut diag,
                &mut stack,
                &mut item_count,
            )?;
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "note") {
            if let Some((pos, p_names, text)) = parse_seq_note(rest) {
                let mut pids = Vec::new();
                for name in p_names {
                    pids.push(ensure_participant(
                        &mut diag,
                        &mut part_idx,
                        &name,
                        None,
                        None,
                    )?);
                }
                push_item(
                    SeqItem::Note {
                        position: pos,
                        participants: pids,
                        text,
                    },
                    &mut diag,
                    &mut stack,
                    &mut item_count,
                )?;
            }
            continue;
        }

        // Control block openers
        if let Some((kind, label, tint)) = parse_seq_block_start(s) {
            stack.push(SeqBlockFrame {
                kind,
                tint_rgb: tint,
                sections: vec![SeqBlockSection {
                    label,
                    items: Vec::new(),
                }],
            });
            continue;
        }

        // Block section dividers (`else`, `and`, `option`)
        if let Some(rest) = strip_keyword_ci(s, "else")
            .or_else(|| strip_keyword_ci(s, "and"))
            .or_else(|| strip_keyword_ci(s, "option"))
        {
            if let Some(top) = stack.last_mut() {
                top.sections.push(SeqBlockSection {
                    label: clean_label(rest),
                    items: Vec::new(),
                });
            }
            continue;
        }

        if lower == "end" {
            if let Some(frame) = stack.pop() {
                push_item(
                    SeqItem::Block {
                        kind: frame.kind,
                        tint_rgb: frame.tint_rgb,
                        sections: frame.sections,
                    },
                    &mut diag,
                    &mut stack,
                    &mut item_count,
                )?;
            }
            continue;
        }

        // Message line: `From->>To: Label`
        if let Some((from_s, arrow, act_t, deact_s, to_s, label)) = parse_seq_message(s) {
            let from = ensure_participant(&mut diag, &mut part_idx, from_s, None, None)?;
            let to = ensure_participant(&mut diag, &mut part_idx, to_s, None, None)?;
            push_item(
                SeqItem::Message {
                    from,
                    to,
                    arrow,
                    label,
                    activate_target: act_t,
                    deactivate_source: deact_s,
                },
                &mut diag,
                &mut stack,
                &mut item_count,
            )?;
        }
    }

    // Close any unclosed blocks gracefully
    while let Some(frame) = stack.pop() {
        let _ = push_item(
            SeqItem::Block {
                kind: frame.kind,
                tint_rgb: frame.tint_rgb,
                sections: frame.sections,
            },
            &mut diag,
            &mut stack,
            &mut item_count,
        );
    }

    if diag.participants.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: 1,
            message: pinara_core::tr!("editor.markdown.mermaid_sequence_empty").to_string(),
        });
    }
    Ok(diag)
}

fn parse_participant_decl(rest: &str) -> (String, Option<String>) {
    // Support `id as Display Label` (case-insensitive ` as `)
    let bytes = rest.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        if bytes[i].is_ascii_whitespace()
            && bytes[i + 1].eq_ignore_ascii_case(&b'a')
            && bytes[i + 2].eq_ignore_ascii_case(&b's')
            && bytes[i + 3].is_ascii_whitespace()
        {
            let id = rest[..i].trim().to_string();
            let label = clean_label(&rest[i + 4..]);
            return (id, (!label.is_empty()).then_some(label));
        }
    }
    let id = rest.trim().to_string();
    (id, None)
}

fn parse_seq_note(rest: &str) -> Option<(SeqNotePosition, Vec<String>, String)> {
    let (head, text_raw) = rest.split_once(':')?;
    let text = clean_label(text_raw);
    let head_trim = head.trim();
    let lower = head_trim.to_ascii_lowercase();

    let (pos, targets_str) = if lower.starts_with("right of ") {
        (SeqNotePosition::RightOf, &head_trim[9..])
    } else if lower.starts_with("left of ") {
        (SeqNotePosition::LeftOf, &head_trim[8..])
    } else if lower.starts_with("over ") {
        (SeqNotePosition::Over, &head_trim[5..])
    } else {
        return None;
    };

    let targets: Vec<String> = targets_str
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if targets.is_empty() {
        return None;
    }
    Some((pos, targets, text))
}

fn parse_seq_block_start(s: &str) -> Option<(SeqBlockKind, String, Option<u32>)> {
    let pairs = [
        ("loop", SeqBlockKind::Loop),
        ("alt", SeqBlockKind::Alt),
        ("opt", SeqBlockKind::Opt),
        ("par", SeqBlockKind::Par),
        ("critical", SeqBlockKind::Critical),
        ("break", SeqBlockKind::Break),
        ("rect", SeqBlockKind::Rect),
    ];
    for (kw, kind) in pairs {
        if let Some(rest) = strip_keyword_ci(s, kw) {
            if kind == SeqBlockKind::Rect {
                let tint = parse_css_color(rest);
                return Some((kind, String::new(), tint));
            }
            return Some((kind, clean_label(rest), None));
        }
    }
    None
}

fn parse_seq_message(s: &str) -> Option<(&str, SeqArrowKind, bool, bool, &str, String)> {
    // Check longest arrow tokens first!
    const ARROWS: &[(&str, SeqArrowKind)] = &[
        ("-->>", SeqArrowKind::DottedArrow),
        ("->>", SeqArrowKind::SolidArrow),
        ("-->", SeqArrowKind::DottedLine),
        ("->", SeqArrowKind::SolidLine),
        ("--)", SeqArrowKind::DottedOpenArrow),
        ("-)", SeqArrowKind::SolidOpenArrow),
        ("--x", SeqArrowKind::DottedCross),
        ("-x", SeqArrowKind::SolidCross),
    ];

    let (lhs_rhs, label_raw) = match s.split_once(':') {
        Some((a, b)) => (a, b),
        None => (s, ""),
    };

    for &(tok, kind) in ARROWS {
        if let Some(idx) = lhs_rhs.find(tok) {
            let from = lhs_rhs[..idx].trim();
            let mut to_part = lhs_rhs[idx + tok.len()..].trim();
            let mut activate_target = false;
            let mut deactivate_source = false;
            if let Some(stripped) = to_part.strip_prefix('+') {
                activate_target = true;
                to_part = stripped.trim();
            } else if let Some(stripped) = to_part.strip_prefix('-') {
                deactivate_source = true;
                to_part = stripped.trim();
            }
            if !from.is_empty() && !to_part.is_empty() {
                return Some((
                    from,
                    kind,
                    activate_target,
                    deactivate_source,
                    to_part,
                    clean_label(label_raw),
                ));
            }
        }
    }
    None
}

// ============================================================================
// 3. State Diagram Parser
// ============================================================================

fn parse_state(body: &[(usize, String)]) -> Result<StateDiagram, MermaidParseError> {
    let mut diag = StateDiagram::default();
    let mut state_index: HashMap<String, usize> = HashMap::new();
    let mut comp_stack: Vec<usize> = Vec::new();
    let mut start_counter = 0usize;
    let mut end_counter = 0usize;

    let ensure_state = |diag: &mut StateDiagram,
                        map: &mut HashMap<String, usize>,
                        id: &str,
                        label: Option<String>,
                        kind: StateNodeKind,
                        parent: Option<usize>|
     -> Result<String, MermaidParseError> {
        let key = id.trim().to_string();
        if let Some(&idx) = map.get(&key) {
            if let Some(l) = label {
                diag.states[idx].label = l;
            }
            if kind != StateNodeKind::Normal {
                diag.states[idx].kind = kind;
            }
            if diag.states[idx].parent.is_none() && parent.is_some() {
                diag.states[idx].parent = parent;
            }
            return Ok(key);
        }
        if diag.states.len() >= MAX_MERMAID_NODES {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_state_too_many_nodes",
                    max = MAX_MERMAID_NODES
                ),
            });
        }
        let idx = diag.states.len();
        diag.states.push(StateNode {
            id: key.clone(),
            label: label.unwrap_or_else(|| key.clone()),
            description: None,
            kind,
            parent,
        });
        map.insert(key.clone(), idx);
        Ok(key)
    };

    for &(_line_no, ref line) in body {
        let s = line.trim();
        if s.is_empty() || s.starts_with("note ") || s.starts_with("Note ") || s == "end note" {
            continue;
        }
        if s == "}" {
            comp_stack.pop();
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "direction") {
            if let Some(dir) = FlowDirection::parse(rest)
                && comp_stack.is_empty()
            {
                diag.direction = dir;
            }
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "title") {
            let t = clean_label(rest.trim_start_matches(':'));
            if !t.is_empty() {
                diag.title = Some(t);
            }
            continue;
        }

        // Composite state opener: `state "Name" as id {` or `state id {`
        if let Some(rest) = strip_keyword_ci(s, "state") {
            let parent = comp_stack.last().copied();
            if let Some(before_brace) = rest.strip_suffix('{') {
                let b = before_brace.trim();
                let (id, title) = parse_state_alias(b);
                let c_idx = diag.composites.len();
                diag.composites.push(StateComposite { id, title, parent });
                comp_stack.push(c_idx);
                continue;
            }
            // `state id <<choice>>` / `<<fork>>` / `<<join>>`
            if rest.contains("<<choice>>") || rest.contains("[[choice]]") {
                let id = rest.split_whitespace().next().unwrap_or("");
                if !id.is_empty() {
                    ensure_state(
                        &mut diag,
                        &mut state_index,
                        id,
                        Some(String::new()),
                        StateNodeKind::Choice,
                        parent,
                    )?;
                }
                continue;
            }
            if rest.contains("<<fork>>")
                || rest.contains("<<join>>")
                || rest.contains("[[fork]]")
                || rest.contains("[[join]]")
            {
                let id = rest.split_whitespace().next().unwrap_or("");
                if !id.is_empty() {
                    ensure_state(
                        &mut diag,
                        &mut state_index,
                        id,
                        Some(String::new()),
                        StateNodeKind::ForkJoin,
                        parent,
                    )?;
                }
                continue;
            }
            let (id, title) = parse_state_alias(rest);
            if !id.is_empty() {
                ensure_state(
                    &mut diag,
                    &mut state_index,
                    &id,
                    Some(title),
                    StateNodeKind::Normal,
                    parent,
                )?;
            }
            continue;
        }

        // Transition: `s1 --> s2 : label`
        if let Some(arrow_pos) = s.find("-->") {
            let from_raw = s[..arrow_pos].trim();
            let after = s[arrow_pos + 3..].trim();
            let (to_raw, label) = match after.split_once(':') {
                Some((t, l)) => {
                    let lbl = clean_label(l);
                    (t.trim(), (!lbl.is_empty()).then_some(lbl))
                }
                None => (after, None),
            };
            let parent = comp_stack.last().copied();
            let from_id = if from_raw == "[*]" {
                let key = format!("__start_{start_counter}");
                start_counter += 1;
                ensure_state(
                    &mut diag,
                    &mut state_index,
                    &key,
                    Some(String::new()),
                    StateNodeKind::Start,
                    parent,
                )?
            } else {
                ensure_state(
                    &mut diag,
                    &mut state_index,
                    from_raw,
                    None,
                    StateNodeKind::Normal,
                    parent,
                )?
            };
            let to_id = if to_raw == "[*]" {
                let key = format!("__end_{end_counter}");
                end_counter += 1;
                ensure_state(
                    &mut diag,
                    &mut state_index,
                    &key,
                    Some(String::new()),
                    StateNodeKind::End,
                    parent,
                )?
            } else {
                ensure_state(
                    &mut diag,
                    &mut state_index,
                    to_raw,
                    None,
                    StateNodeKind::Normal,
                    parent,
                )?
            };
            if diag.transitions.len() < MAX_MERMAID_EDGES {
                diag.transitions.push(StateTransition {
                    from: from_id,
                    to: to_id,
                    label,
                });
            }
            continue;
        }

        // Description line: `s1 : Description`
        if let Some((id_raw, desc_raw)) = s.split_once(':') {
            let id = id_raw.trim();
            let desc = clean_label(desc_raw);
            if !id.is_empty() && !id.contains(' ') {
                let parent = comp_stack.last().copied();
                let key = ensure_state(
                    &mut diag,
                    &mut state_index,
                    id,
                    None,
                    StateNodeKind::Normal,
                    parent,
                )?;
                if let Some(&idx) = state_index.get(&key) {
                    let node = &mut diag.states[idx];
                    match &mut node.description {
                        Some(existing) => {
                            existing.push('\n');
                            existing.push_str(&desc);
                        }
                        None => node.description = Some(desc),
                    }
                }
            }
        }
    }

    if diag.states.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: 1,
            message: pinara_core::tr!("editor.markdown.mermaid_state_empty").to_string(),
        });
    }
    Ok(diag)
}

fn parse_state_alias(raw: &str) -> (String, String) {
    let r = raw.trim();
    let bytes = r.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        if bytes[i].is_ascii_whitespace()
            && bytes[i + 1].eq_ignore_ascii_case(&b'a')
            && bytes[i + 2].eq_ignore_ascii_case(&b's')
            && bytes[i + 3].is_ascii_whitespace()
        {
            let title = clean_label(&r[..i]);
            let id = r[i + 4..].trim().to_string();
            return (id, title);
        }
    }
    let clean = clean_label(r);
    (clean.clone(), clean)
}

// ============================================================================
// 4. Class Diagram Parser
// ============================================================================

fn parse_class(body: &[(usize, String)]) -> Result<ClassDiagram, MermaidParseError> {
    let mut diag = ClassDiagram::default();
    let mut cls_index: HashMap<String, usize> = HashMap::new();
    let mut active_class: Option<usize> = None;

    let ensure_class = |diag: &mut ClassDiagram,
                        map: &mut HashMap<String, usize>,
                        id: &str,
                        label: Option<String>|
     -> Result<usize, MermaidParseError> {
        let key = id.trim().trim_matches('`').to_string();
        if let Some(&idx) = map.get(&key) {
            if let Some(l) = label {
                diag.classes[idx].label = l;
            }
            return Ok(idx);
        }
        if diag.classes.len() >= MAX_MERMAID_NODES {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_class_too_many_nodes",
                    max = MAX_MERMAID_NODES
                ),
            });
        }
        let idx = diag.classes.len();
        diag.classes.push(ClassEntity {
            id: key.clone(),
            label: label.unwrap_or_else(|| key.clone()),
            annotation: None,
            fields: Vec::new(),
            methods: Vec::new(),
        });
        map.insert(key, idx);
        Ok(idx)
    };

    for &(_line_no, ref line) in body {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }

        if let Some(c_idx) = active_class {
            if s == "}" {
                active_class = None;
                continue;
            }
            if s.starts_with("<<") && s.ends_with(">>") {
                diag.classes[c_idx].annotation = Some(s.to_string());
            } else if s.contains('(') && s.contains(')') {
                diag.classes[c_idx]
                    .methods
                    .push(decode_class_generics(&clean_label(s)));
            } else {
                diag.classes[c_idx]
                    .fields
                    .push(decode_class_generics(&clean_label(s)));
            }
            continue;
        }

        if let Some(rest) = strip_keyword_ci(s, "direction") {
            if let Some(dir) = FlowDirection::parse(rest) {
                diag.direction = dir;
            }
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "title") {
            let t = clean_label(rest.trim_start_matches(':'));
            if !t.is_empty() {
                diag.title = Some(t);
            }
            continue;
        }

        // `<<interface>> Name`
        if s.starts_with("<<")
            && let Some(end_ann) = s.find(">>")
        {
            let ann = s[..end_ann + 2].to_string();
            let target = s[end_ann + 2..].trim();
            if !target.is_empty() {
                let idx = ensure_class(&mut diag, &mut cls_index, target, None)?;
                diag.classes[idx].annotation = Some(ann);
            }
            continue;
        }

        // `class Foo {` or `class Foo["Display"] {` or `class Foo`
        if let Some(rest) = strip_keyword_ci(s, "class") {
            let opens_block = rest.ends_with('{');
            let head = rest.trim_end_matches('{').trim();
            let (id, label) = if let Some(bp) = head.find('[')
                && head.ends_with(']')
            {
                (
                    head[..bp].trim().to_string(),
                    Some(clean_label(&head[bp + 1..head.len() - 1])),
                )
            } else {
                (
                    head.split_whitespace().next().unwrap_or("").to_string(),
                    None,
                )
            };
            if !id.is_empty() {
                let idx = ensure_class(&mut diag, &mut cls_index, &id, label)?;
                if opens_block {
                    active_class = Some(idx);
                }
            }
            continue;
        }

        // Relationship line
        if let Some(rel) = parse_class_relation(s) {
            ensure_class(&mut diag, &mut cls_index, &rel.from, None)?;
            ensure_class(&mut diag, &mut cls_index, &rel.to, None)?;
            if diag.relations.len() < MAX_MERMAID_EDGES {
                diag.relations.push(rel);
            }
            continue;
        }

        // Inline member: `ClassName : +field`
        if let Some((cls_raw, member_raw)) = s.split_once(':') {
            let cls_id = cls_raw.trim();
            let member = decode_class_generics(&clean_label(member_raw));
            if !cls_id.is_empty() && !cls_id.contains(' ') && !member.is_empty() {
                let idx = ensure_class(&mut diag, &mut cls_index, cls_id, None)?;
                if member.contains('(') && member.contains(')') {
                    diag.classes[idx].methods.push(member);
                } else {
                    diag.classes[idx].fields.push(member);
                }
            }
        }
    }

    if diag.classes.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: 1,
            message: pinara_core::tr!("editor.markdown.mermaid_class_empty").to_string(),
        });
    }
    Ok(diag)
}

/// Converts Mermaid class-diagram generic delimiters `Option~T~` / `Map~K, V~` into `Option<T>`.
fn decode_class_generics(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut open = false;
    for ch in raw.chars() {
        if ch == '~' {
            out.push(if open { '>' } else { '<' });
            open = !open;
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_class_relation(s: &str) -> Option<ClassRelation> {
    let (expr, label) = match s.split_once(':') {
        Some((l, r)) => {
            let lbl = clean_label(r);
            (l.trim(), (!lbl.is_empty()).then_some(lbl))
        }
        None => (s.trim(), None),
    };

    // Ordered longest operators first
    const OPS: &[(&str, EdgeLineStyle, ArrowEnd, ArrowEnd)] = &[
        (
            "<|--",
            EdgeLineStyle::Solid,
            ArrowEnd::HollowTriangle,
            ArrowEnd::None,
        ),
        (
            "--|>",
            EdgeLineStyle::Solid,
            ArrowEnd::None,
            ArrowEnd::HollowTriangle,
        ),
        (
            "<|..",
            EdgeLineStyle::Dotted,
            ArrowEnd::HollowTriangle,
            ArrowEnd::None,
        ),
        (
            "..|>",
            EdgeLineStyle::Dotted,
            ArrowEnd::None,
            ArrowEnd::HollowTriangle,
        ),
        (
            "<-->",
            EdgeLineStyle::Solid,
            ArrowEnd::Arrow,
            ArrowEnd::Arrow,
        ),
        (
            "<..>",
            EdgeLineStyle::Dotted,
            ArrowEnd::Arrow,
            ArrowEnd::Arrow,
        ),
        (
            "*--",
            EdgeLineStyle::Solid,
            ArrowEnd::FilledDiamond,
            ArrowEnd::None,
        ),
        (
            "--*",
            EdgeLineStyle::Solid,
            ArrowEnd::None,
            ArrowEnd::FilledDiamond,
        ),
        (
            "o--",
            EdgeLineStyle::Solid,
            ArrowEnd::HollowDiamond,
            ArrowEnd::None,
        ),
        (
            "--o",
            EdgeLineStyle::Solid,
            ArrowEnd::None,
            ArrowEnd::HollowDiamond,
        ),
        (
            "*..",
            EdgeLineStyle::Dotted,
            ArrowEnd::FilledDiamond,
            ArrowEnd::None,
        ),
        (
            "..*",
            EdgeLineStyle::Dotted,
            ArrowEnd::None,
            ArrowEnd::FilledDiamond,
        ),
        (
            "o..",
            EdgeLineStyle::Dotted,
            ArrowEnd::HollowDiamond,
            ArrowEnd::None,
        ),
        (
            "..o",
            EdgeLineStyle::Dotted,
            ArrowEnd::None,
            ArrowEnd::HollowDiamond,
        ),
        ("<--", EdgeLineStyle::Solid, ArrowEnd::Arrow, ArrowEnd::None),
        ("-->", EdgeLineStyle::Solid, ArrowEnd::None, ArrowEnd::Arrow),
        (
            "<..",
            EdgeLineStyle::Dotted,
            ArrowEnd::Arrow,
            ArrowEnd::None,
        ),
        (
            "..>",
            EdgeLineStyle::Dotted,
            ArrowEnd::None,
            ArrowEnd::Arrow,
        ),
        ("--", EdgeLineStyle::Solid, ArrowEnd::None, ArrowEnd::None),
        ("..", EdgeLineStyle::Dotted, ArrowEnd::None, ArrowEnd::None),
    ];

    for &(op, line_style, start_arrow, end_arrow) in OPS {
        if let Some(idx) = find_outside_quotes(expr, op) {
            let left = expr[..idx].trim();
            let right = expr[idx + op.len()..].trim();
            let (from, from_card) = split_entity_and_card(left, true)?;
            let (to, to_card) = split_entity_and_card(right, false)?;
            return Some(ClassRelation {
                from,
                to,
                line_style,
                start_arrow,
                end_arrow,
                from_card,
                to_card,
                label,
            });
        }
    }
    None
}

fn split_entity_and_card(side: &str, card_on_right: bool) -> Option<(String, Option<String>)> {
    let s = side.trim();
    if s.is_empty() {
        return None;
    }
    if card_on_right {
        if s.ends_with('"')
            && let Some(q_start) = s[..s.len() - 1].rfind('"')
        {
            let entity = s[..q_start].trim();
            let card = s[q_start + 1..s.len() - 1].trim().to_string();
            if !entity.is_empty() {
                return Some((entity.to_string(), (!card.is_empty()).then_some(card)));
            }
        }
        Some((s.to_string(), None))
    } else {
        if s.starts_with('"')
            && let Some(q_end) = s[1..].find('"')
        {
            let card = s[1..1 + q_end].trim().to_string();
            let entity = s[1 + q_end + 1..].trim();
            if !entity.is_empty() {
                return Some((entity.to_string(), (!card.is_empty()).then_some(card)));
            }
        }
        Some((s.to_string(), None))
    }
}

// ============================================================================
// 5. ER Diagram Parser
// ============================================================================

fn parse_er(body: &[(usize, String)]) -> Result<ErDiagram, MermaidParseError> {
    let mut diag = ErDiagram::default();
    let mut ent_idx: HashMap<String, usize> = HashMap::new();
    let mut active_ent: Option<usize> = None;

    let ensure_entity = |diag: &mut ErDiagram,
                         map: &mut HashMap<String, usize>,
                         id: &str|
     -> Result<usize, MermaidParseError> {
        let key = unquote_simple(id.trim());
        if let Some(&idx) = map.get(&key) {
            return Ok(idx);
        }
        if diag.entities.len() >= MAX_MERMAID_NODES {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_er_too_many_entities",
                    max = MAX_MERMAID_NODES
                ),
            });
        }
        let idx = diag.entities.len();
        diag.entities.push(ErEntity {
            id: key.clone(),
            label: key.clone(),
            attributes: Vec::new(),
        });
        map.insert(key, idx);
        Ok(idx)
    };

    for &(_line_no, ref line) in body {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }

        if let Some(e_idx) = active_ent {
            if s == "}" {
                active_ent = None;
                continue;
            }
            if let Some(attr) = parse_er_attribute(s) {
                diag.entities[e_idx].attributes.push(attr);
            }
            continue;
        }

        if let Some(rest) = strip_keyword_ci(s, "direction") {
            if let Some(dir) = FlowDirection::parse(rest) {
                diag.direction = dir;
            }
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "title") {
            let t = clean_label(rest.trim_start_matches(':'));
            if !t.is_empty() {
                diag.title = Some(t);
            }
            continue;
        }

        // Entity attribute block opener: `USER {`
        if let Some(head) = s.strip_suffix('{') {
            let name = head.trim();
            if !name.is_empty() {
                let idx = ensure_entity(&mut diag, &mut ent_idx, name)?;
                active_ent = Some(idx);
            }
            continue;
        }

        // Relationship: `USER ||--o{ NOTE : owns`
        if let Some(rel) = parse_er_relation(s) {
            ensure_entity(&mut diag, &mut ent_idx, &rel.from)?;
            ensure_entity(&mut diag, &mut ent_idx, &rel.to)?;
            if diag.relations.len() < MAX_MERMAID_EDGES {
                diag.relations.push(rel);
            }
        }
    }

    if diag.entities.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: 1,
            message: pinara_core::tr!("editor.markdown.mermaid_er_empty").to_string(),
        });
    }
    Ok(diag)
}

fn parse_er_attribute(line: &str) -> Option<ErAttribute> {
    let (main_part, comment) = if let Some(q1) = line.find('"')
        && let Some(q2) = line[q1 + 1..].rfind('"')
    {
        (
            line[..q1].trim(),
            Some(clean_label(&line[q1 + 1..q1 + 1 + q2])),
        )
    } else {
        (line.trim(), None)
    };

    let parts: Vec<&str> = main_part.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    Some(ErAttribute {
        attr_type: parts[0].to_string(),
        name: parts[1].to_string(),
        keys: if parts.len() > 2 {
            parts[2..].join(" ")
        } else {
            String::new()
        },
        comment,
    })
}

fn parse_er_relation(s: &str) -> Option<ErRelation> {
    let (expr, label) = match s.split_once(':') {
        Some((l, r)) => (l.trim(), clean_label(r)),
        None => (s.trim(), String::new()),
    };

    // Look for `--` or `..` bounded by crow's foot cardinality symbols on each side
    for (mid, identifying) in [("--", true), ("..", false)] {
        if let Some(mid_idx) = find_outside_quotes(expr, mid) {
            let before = &expr[..mid_idx];
            let after = &expr[mid_idx + 2..];

            let left_cards = [
                ("||", ArrowEnd::CrowOne),
                ("|o", ArrowEnd::CrowZeroOrOne),
                ("o|", ArrowEnd::CrowZeroOrOne),
                ("}|", ArrowEnd::CrowOneOrMore),
                ("}o", ArrowEnd::CrowMany),
            ];
            let right_cards = [
                ("||", ArrowEnd::CrowOne),
                ("o|", ArrowEnd::CrowZeroOrOne),
                ("|o", ArrowEnd::CrowZeroOrOne),
                ("|{", ArrowEnd::CrowOneOrMore),
                ("o{", ArrowEnd::CrowMany),
            ];

            let mut start_card = None;
            let mut from_str = "";
            for (tok, card) in left_cards {
                if let Some(stripped) = before.strip_suffix(tok) {
                    start_card = Some(card);
                    from_str = stripped.trim();
                    break;
                }
            }

            let mut end_card = None;
            let mut to_str = "";
            for (tok, card) in right_cards {
                if let Some(stripped) = after.strip_prefix(tok) {
                    end_card = Some(card);
                    to_str = stripped.trim();
                    break;
                }
            }

            if let (Some(sc), Some(ec)) = (start_card, end_card)
                && !from_str.is_empty()
                && !to_str.is_empty()
            {
                return Some(ErRelation {
                    from: unquote_simple(from_str),
                    to: unquote_simple(to_str),
                    start_card: sc,
                    end_card: ec,
                    identifying,
                    label,
                });
            }
        }
    }
    None
}

// ============================================================================
// 6. Pie Chart Parser
// ============================================================================

fn parse_pie(header: &str, body: &[(usize, String)]) -> Result<PieDiagram, MermaidParseError> {
    let mut diag = PieDiagram::default();
    let rest = strip_keyword_ci(header, "pie").unwrap_or("");
    if rest.to_ascii_lowercase().contains("showdata") {
        diag.show_data = true;
    }
    if let Some(t_idx) = rest.to_ascii_lowercase().find("title") {
        let t = clean_label(&rest[t_idx + 5..]);
        if !t.is_empty() {
            diag.title = Some(t);
        }
    }

    for &(line_no, ref line) in body {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "title") {
            let t = clean_label(rest.trim_start_matches(':'));
            if !t.is_empty() {
                diag.title = Some(t);
            }
            continue;
        }
        if let Some((lbl_raw, val_raw)) = s.split_once(':') {
            let label = clean_label(lbl_raw);
            let val: f64 = val_raw
                .trim()
                .parse()
                .map_err(|_| MermaidParseError::Syntax {
                    line: line_no,
                    message: pinara_core::tr!(
                        "editor.markdown.mermaid_pie_invalid_value",
                        value = val_raw.trim()
                    ),
                })?;
            if val < 0.0 || !val.is_finite() {
                return Err(MermaidParseError::Syntax {
                    line: line_no,
                    message: pinara_core::tr!("editor.markdown.mermaid_pie_non_negative")
                        .to_string(),
                });
            }
            if diag.slices.len() >= MAX_MERMAID_PIE_SLICES {
                return Err(MermaidParseError::TooLarge {
                    message: pinara_core::tr!(
                        "editor.markdown.mermaid_pie_too_many_slices",
                        max = MAX_MERMAID_PIE_SLICES
                    ),
                });
            }
            if val > 0.0 {
                diag.slices.push(PieSlice { label, value: val });
            }
        }
    }

    if diag.slices.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: 1,
            message: pinara_core::tr!("editor.markdown.mermaid_pie_empty").to_string(),
        });
    }
    Ok(diag)
}

// ============================================================================
// 7. Mindmap Parser (preserves raw indentation)
// ============================================================================

fn parse_mindmap(
    full_text: &str,
    header_line_no: usize,
) -> Result<MindmapDiagram, MermaidParseError> {
    let mut entries: Vec<(usize, String, NodeShape)> = Vec::new();
    for (idx, raw) in full_text.lines().enumerate() {
        let line_no = idx + 1;
        if line_no <= header_line_no {
            continue;
        }
        let cleaned = strip_comment(raw);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || trimmed.starts_with("::icon(") || trimmed.starts_with(":::") {
            continue;
        }
        let indent = cleaned
            .chars()
            .take_while(|c| c.is_whitespace())
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum::<usize>();
        let (shape, label) = parse_mindmap_node_text(trimmed);
        if entries.len() >= MAX_MERMAID_NODES {
            return Err(MermaidParseError::TooLarge {
                message: pinara_core::tr!(
                    "editor.markdown.mermaid_mindmap_too_many_nodes",
                    max = MAX_MERMAID_NODES
                ),
            });
        }
        entries.push((indent, label, shape));
    }

    if entries.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: header_line_no,
            message: pinara_core::tr!("editor.markdown.mermaid_mindmap_no_root").to_string(),
        });
    }

    // Build tree from indentation stack
    let mut stack: Vec<(usize, MindmapNode)> = Vec::new();
    for (indent, label, shape) in entries {
        let node = MindmapNode {
            label,
            shape,
            children: Vec::new(),
        };
        while stack.len() > 1 && stack.last().is_some_and(|(top_ind, _)| *top_ind >= indent) {
            let (_, completed) = stack.pop().unwrap();
            if let Some((_, parent)) = stack.last_mut() {
                parent.children.push(completed);
            }
        }
        stack.push((indent, node));
    }
    while stack.len() > 1 {
        let (_, completed) = stack.pop().unwrap();
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(completed);
        }
    }

    let root = stack.pop().unwrap().1;
    Ok(MindmapDiagram { title: None, root })
}

fn parse_mindmap_node_text(s: &str) -> (NodeShape, String) {
    // Strip optional leading node id before shape delimiter, e.g. `root((中心主题))`
    let specs: &[(&str, &str, NodeShape)] = &[
        ("(((", ")))", NodeShape::DoubleCircle),
        ("((", "))", NodeShape::Circle),
        ("{{", "}}", NodeShape::Hexagon),
        ("([", "])", NodeShape::Stadium),
        ("[", "]", NodeShape::Rect),
        ("(", ")", NodeShape::Rounded),
    ];
    for &(open, close, shape) in specs {
        if let Some(open_pos) = s.find(open)
            && s.ends_with(close)
            && open_pos + open.len() <= s.len() - close.len()
        {
            let prefix = s[..open_pos].trim();
            if prefix.is_empty()
                || prefix
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
            {
                let inner = &s[open_pos + open.len()..s.len() - close.len()];
                return (shape, clean_label(inner));
            }
        }
    }
    (NodeShape::Rounded, clean_label(s))
}

// ============================================================================
// 8. Gantt Chart Parser
// ============================================================================

fn parse_gantt(body: &[(usize, String)]) -> Result<GanttDiagram, MermaidParseError> {
    let mut diag = GanttDiagram::default();
    let mut current_section = String::new();
    let mut task_ends: HashMap<String, f32> = HashMap::new();
    let mut last_end_day: f32 = 0.0;
    let mut base_epoch_day: Option<i64> = None;

    for &(_line_no, ref line) in body {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "title") {
            let t = clean_label(rest.trim_start_matches(':'));
            if !t.is_empty() {
                diag.title = Some(t);
            }
            continue;
        }
        if strip_keyword_ci(s, "dateformat").is_some()
            || strip_keyword_ci(s, "axisformat").is_some()
            || strip_keyword_ci(s, "excludes").is_some()
            || strip_keyword_ci(s, "includes").is_some()
            || strip_keyword_ci(s, "todaymarker").is_some()
            || strip_keyword_ci(s, "tickinterval").is_some()
        {
            continue;
        }
        if let Some(rest) = strip_keyword_ci(s, "section") {
            let sec = clean_label(rest);
            if !sec.is_empty() {
                current_section = sec;
                if !diag.sections.contains(&current_section) {
                    diag.sections.push(current_section.clone());
                }
            }
            continue;
        }

        // Task line: `Task Name : [tags], [id], [start], [duration]`
        if let Some((label_raw, meta_raw)) = s.split_once(':') {
            let label = clean_label(label_raw);
            if label.is_empty() {
                continue;
            }
            if diag.tasks.len() >= MAX_MERMAID_GANTT_TASKS {
                return Err(MermaidParseError::TooLarge {
                    message: pinara_core::tr!(
                        "editor.markdown.mermaid_gantt_too_many_tasks",
                        max = MAX_MERMAID_GANTT_TASKS
                    ),
                });
            }
            if !diag.sections.contains(&current_section) {
                diag.sections.push(current_section.clone());
            }

            let mut status = GanttTaskStatus::Normal;
            let mut id: Option<String> = None;
            let mut start_day: Option<f32> = None;
            let mut end_day: Option<f32> = None;
            let mut duration_days: Option<f32> = None;

            for raw_tok in meta_raw.split(',') {
                let tok = raw_tok.trim();
                if tok.is_empty() {
                    continue;
                }
                let lower = tok.to_ascii_lowercase();
                match lower.as_str() {
                    "done" => {
                        status = GanttTaskStatus::Done;
                        continue;
                    }
                    "active" => {
                        status = GanttTaskStatus::Active;
                        continue;
                    }
                    "crit" => {
                        status = GanttTaskStatus::Critical;
                        continue;
                    }
                    "milestone" => {
                        status = GanttTaskStatus::Milestone;
                        continue;
                    }
                    _ => {}
                }

                if let Some(after_rest) = strip_keyword_ci(tok, "after") {
                    let mut max_end: Option<f32> = None;
                    for dep in after_rest.split_whitespace() {
                        if let Some(&d_end) = task_ends.get(dep) {
                            max_end = Some(max_end.map_or(d_end, |m| m.max(d_end)));
                        }
                    }
                    start_day = Some(max_end.unwrap_or(last_end_day));
                    continue;
                }

                if let Some(epoch) = parse_iso_date_days(tok) {
                    let base = *base_epoch_day.get_or_insert(epoch);
                    let rel = (epoch - base) as f32;
                    if start_day.is_none() {
                        start_day = Some(rel);
                    } else {
                        end_day = Some(rel);
                    }
                    continue;
                }

                if let Some(dur) = parse_gantt_duration_days(tok) {
                    duration_days = Some(dur);
                    continue;
                }

                // Otherwise treat as task ID if first non-date/duration identifier
                if id.is_none()
                    && tok
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                {
                    id = Some(tok.to_string());
                }
            }

            let st = start_day.unwrap_or(last_end_day);
            let dur = if status == GanttTaskStatus::Milestone {
                0.0
            } else if let Some(d) = duration_days {
                d.max(0.5)
            } else if let Some(e) = end_day {
                (e - st).max(1.0)
            } else {
                3.0
            };

            let end_pos = st + dur;
            last_end_day = end_pos;
            if let Some(ref tid) = id {
                task_ends.insert(tid.clone(), end_pos);
            }

            diag.tasks.push(GanttTask {
                id,
                label,
                section: current_section.clone(),
                status,
                start_day: st,
                duration_days: dur,
            });
        }
    }

    if diag.tasks.is_empty() {
        return Err(MermaidParseError::Syntax {
            line: 1,
            message: pinara_core::tr!("editor.markdown.mermaid_gantt_empty").to_string(),
        });
    }

    // Normalize negative start_day if an earlier date appeared after the first task
    let min_start = diag
        .tasks
        .iter()
        .map(|t| t.start_day)
        .fold(f32::INFINITY, f32::min);
    if min_start.is_finite() && min_start < 0.0 {
        let shift = -min_start;
        for t in &mut diag.tasks {
            t.start_day += shift;
        }
        if let Some(base) = base_epoch_day {
            base_epoch_day = Some(base - shift.round() as i64);
        }
    }
    diag.start_epoch_days = base_epoch_day;
    Ok(diag)
}

/// Parses `YYYY-MM-DD` to days since 1970-01-01 (Howard Hinnant's civil algorithm).
pub(crate) fn parse_iso_date_days(s: &str) -> Option<i64> {
    let mut parts = s.trim().split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y_adj = y - if m <= 2 { 1 } else { 0 };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = (y_adj - era * 400) as u64;
    let mp = (if m > 2 { m - 3 } else { m + 9 }) as u64;
    let doy = (153 * mp + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

/// Formats days since 1970-01-01 as `MM-DD`.
pub(crate) fn format_epoch_day_md(days: i64) -> String {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{m:02}-{d:02}")
}

fn parse_gantt_duration_days(s: &str) -> Option<f32> {
    let s = s.trim();
    let last_ch = s.chars().last()?;
    if !last_ch.is_ascii_alphabetic() {
        return None;
    }
    let num_str = &s[..s.len() - last_ch.len_utf8()];
    if num_str.is_empty() {
        return None;
    }
    let val: f32 = num_str.parse().ok()?;
    if val < 0.0 || !val.is_finite() {
        return None;
    }
    match last_ch.to_ascii_lowercase() {
        'd' => Some(val),
        'w' => Some(val * 7.0),
        'h' => Some((val / 24.0).max(0.25)),
        'm' => Some((val / 1440.0).max(0.1)),
        _ => None,
    }
}
