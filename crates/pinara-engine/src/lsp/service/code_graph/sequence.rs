use super::*;
use pinara_core::LspRange;
use pinara_core::code_graph::{SequenceFunction, TaskSequence};

const SYMBOL_INFO: &str = "textDocument/symbolInfo";
const MAX_LOOKUPS: usize = 16_384;

#[derive(Debug)]
pub struct SequenceGraph {
    pub graph: TaskSequence,
    pub layout: GraphLayout,
    pub failures: Vec<String>,
}

impl CodeGraphQuery {
    /// A receive may have no call hierarchy path to any sender. Scan the
    /// active target on demand, independently of expanded and hidden edges.
    pub async fn task_sequence(
        &self,
        root: &Path,
        database_dir: Option<&Path>,
        target_sources: Option<&HashSet<FilePathKey>>,
        cancel: &CancelToken,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<SequenceGraph, LspError> {
        let deadline = Instant::now() + SCAN_TIMEOUT;
        let stopped = || cancel.is_cancelled() || Instant::now() >= deadline;
        let interrupted = || {
            if cancel.is_cancelled() {
                cancelled()
            } else {
                LspError::Timeout {
                    method: "textDocument/ast".into(),
                    timeout_ms: SCAN_TIMEOUT.as_millis() as u64,
                }
            }
        };
        let scan = async {
            let snapshot = self.service.snapshot();
            if snapshot.session_id != Some(self.session) {
                return Err(stale());
            }
            if !snapshot.features.ast_supported {
                return Err(unavailable(tr!("code_graph.flow_unavailable")));
            }
            if !snapshot.features.document_symbols_supported {
                return Err(unavailable(tr!("code_graph.symbols_unsupported")));
            }
            let (files, mut limited) = sources(root, database_dir, target_sources, cancel).await?;
            if files.is_empty() {
                return Err(unavailable(tr!("code_graph.no_source")));
            }
            let mut failures = Vec::new();
            let mut functions = Vec::new();
            let mut lookups = 0;
            let mut scanned = 0;
            let mut last_update = Instant::now();
            let mut completed_files = 0;
            progress(0, files.len());
            'files: for (i, path) in files.iter().enumerate() {
                if stopped() {
                    return Err(interrupted());
                }
                let read = async {
                    let doc = self.document(path).await?;
                    let symbols = self.symbols(&doc, path, cancel).await?;
                    Ok::<_, LspError>((doc, symbols))
                }
                .await;
                let (doc, symbols) = match read {
                    Ok(value) => value,
                    Err(err) if recoverable(&err) => {
                        failures.push(format!("{} · {err}", path.display()));
                        continue;
                    }
                    Err(err) => return Err(err),
                };
                for symbol in symbols {
                    if stopped() {
                        return Err(interrupted());
                    }
                    if scanned >= MAX_FUNCTIONS {
                        limited = true;
                        break 'files;
                    }
                    scanned += 1;
                    let position = symbol.position;
                    let analyze = async {
                        // Limit AST responses to one body. A complete SDK
                        // translation unit can exceed the LSP message limit.
                        let selection = LspRange::new(position, position);
                        let (ast, text) = self.ast_source(doc.id, selection, cancel).await?;
                        let mut function = match SequenceFunction::from_ast(
                            path,
                            position,
                            &ast,
                            &text,
                            snapshot.position_encoding,
                            stopped,
                        ) {
                            Ok(function) => function,
                            Err(FlowError::NoBody) => return Ok(None),
                            Err(FlowError::Interrupted) => return Err(interrupted()),
                            Err(_) => {
                                return Err(LspError::InvalidMessage {
                                    message: tr!("code_graph.sequence_invalid").into(),
                                });
                            }
                        };
                        for reference in function.references_mut() {
                            if stopped() {
                                return Err(interrupted());
                            }
                            if lookups >= MAX_LOOKUPS {
                                limited = true;
                                return Ok(None);
                            }
                            lookups += 1;
                            let position = reference.position;
                            let result = self
                                .request(
                                    doc.id,
                                    LspRequestKind::Custom(SYMBOL_INFO.into()),
                                    SYMBOL_INFO,
                                    move |uri, _| build_definition_params(uri, position),
                                    cancel,
                                )
                                .await;
                            let info = match result {
                                Err(LspError::RpcError {
                                    code: JsonRpcError::METHOD_NOT_FOUND,
                                    ..
                                }) => {
                                    return Err(unavailable(tr!(
                                        "code_graph.sequence_no_identity"
                                    )));
                                }
                                other => other?,
                            };
                            reference.resolve(path, &info).map_err(|_| {
                                LspError::InvalidMessage {
                                    message: SYMBOL_INFO.into(),
                                }
                            })?;
                        }
                        Ok(Some(function))
                    }
                    .await;
                    match analyze {
                        Ok(Some(function)) => {
                            if function.unmapped > 0 {
                                let reason =
                                    tr!("code_graph.sequence_unmapped", count = function.unmapped);
                                failures.push(format!(
                                    "{}:{} · {reason}",
                                    path.display(),
                                    position.line + 1
                                ));
                            }
                            functions.push(function);
                        }
                        Ok(None) if lookups >= MAX_LOOKUPS => break 'files,
                        Ok(None) => {}
                        Err(err) if recoverable(&err) && !stopped() => {
                            failures.push(format!(
                                "{}:{} · {err}",
                                path.display(),
                                position.line + 1
                            ));
                        }
                        Err(err) => return Err(err),
                    }
                }
                completed_files = i + 1;
                if last_update.elapsed() >= Duration::from_millis(80) {
                    progress(completed_files, files.len());
                    last_update = Instant::now();
                }
            }
            if completed_files > 0 {
                progress(completed_files, files.len());
            }
            if self.service.snapshot().session_id != Some(self.session) {
                return Err(stale());
            }
            if functions.is_empty()
                && let Some(error) = failures.first()
            {
                return Err(unavailable(error));
            }
            let mut graph = TaskSequence::build(&functions, stopped).ok_or_else(interrupted)?;
            graph.limited |= limited;
            let layout = graph.layout();
            if stopped() {
                return Err(interrupted());
            }
            Ok(SequenceGraph {
                graph,
                layout,
                failures,
            })
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancelled()),
            result = tokio::time::timeout_at(deadline, scan) => result.unwrap_or_else(|_| Err(interrupted())),
        }
    }
}
