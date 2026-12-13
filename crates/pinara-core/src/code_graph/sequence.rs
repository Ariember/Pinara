//! Static interactions in the current build. Symbol identity is supplied by
//! clangd. No cross-task edge is inferred from matching source text.
mod ast;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{FlowError, NodeId};
use crate::{FilePathKey, LspPosition};
use ast::Reference;
pub use ast::SequenceFunction;

const MAX_EVENTS: usize = 512;
const MAX_LINKS: usize = 1024;
const MAX_VISITS: usize = 65_536;
const MAX_CALL_DEPTH: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Symbol {
    usr: String,
    file: Option<FilePathKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceSite {
    pub path: PathBuf,
    pub function: String,
    pub position: LspPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SequenceKind {
    Function,
    Task,
    Callback,
    TaskAndCallback,
    CreateTask,
    Register,
    Send,
    Receive,
}

#[derive(Debug)]
pub struct SequenceEvent {
    pub kind: SequenceKind,
    /// The lane's first event is the definition of its entry function.
    pub lane: NodeId,
    pub site: SequenceSite,
    pub api: String,
    pub argument: String,
    /// Direct call sites from the entry to the containing function.
    pub via: Vec<SequenceSite>,
    /// An initializer is only a possible alias, not a reaching definition.
    pub initializers: Vec<SequenceSite>,
    pub uncertain: bool,
}

#[derive(Debug)]
pub struct SequenceLink {
    pub from: NodeId,
    pub to: NodeId,
    pub symbol: String,
    pub indirect: bool,
}

#[derive(Debug, Default)]
pub struct TaskSequence {
    pub events: Vec<SequenceEvent>,
    pub links: Vec<SequenceLink>,
    pub limited: bool,
}

impl SequenceFunction {
    fn at(&self, position: LspPosition) -> SequenceSite {
        SequenceSite {
            position,
            ..self.site.clone()
        }
    }

    fn initializer(&self, reference: &Reference) -> Option<&ast::Alias> {
        let position = reference.declaration?;
        self.aliases.iter().find(|alias| {
            alias.name == reference.name
                && alias.span.start <= position
                && position < alias.span.end
        })
    }

    // Two different tasks can enter the same helper with different handles.
    // Its parameters and automatic variables cannot identify a shared queue.
    fn local(&self, r: &Reference) -> bool {
        r.symbol
            .as_ref()
            .is_some_and(|symbol| symbol.file.is_some())
            && r.declaration
                .is_some_and(|pos| self.scope.start <= pos && pos < self.scope.end)
    }
}

type Definitions<'a> = HashMap<&'a Symbol, Option<usize>>;

fn definition(definitions: &Definitions<'_>, target: &Reference) -> Option<usize> {
    *definitions.get(target.symbol.as_ref()?)?
}

impl TaskSequence {
    pub fn build(functions: &[SequenceFunction], stopped: impl Fn() -> bool) -> Option<Self> {
        use SequenceKind::*;
        if stopped() {
            return None;
        }
        let mut definitions = Definitions::new();
        for (index, function) in functions.iter().enumerate() {
            if let Some(symbol) = &function.entry.symbol {
                // Multiple definitions (e.g. weak overrides) are ambiguous.
                definitions
                    .entry(symbol)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(index));
            }
        }
        let mut entries = HashMap::new();
        for f in functions {
            for op in &f.operations {
                let kind = match op.kind {
                    Some(CreateTask) => Task,
                    Some(Register) => Callback,
                    _ => continue,
                };
                for target in &op.targets {
                    if let Some(index) = definition(&definitions, target) {
                        entries
                            .entry(index)
                            .and_modify(|old| {
                                if *old != kind {
                                    *old = TaskAndCallback;
                                }
                            })
                            .or_insert(kind);
                    }
                }
            }
        }
        let mut graph = Self::default();
        let mut lanes = HashMap::new();
        let mut placed = HashSet::new();
        let mut sites = Vec::new();
        let mut visits = 0;
        // Preserve source order, expanding only AST-proven direct calls. A
        // shared helper appears once per possible task, never once per call.
        'lanes: for registered in [true, false] {
            for (index, entry) in functions.iter().enumerate() {
                if stopped() {
                    return None;
                }
                if entries.contains_key(&index) != registered
                    || (!registered
                        && (placed.contains(&index)
                            || !entry.operations.iter().any(|op| op.kind.is_some())))
                {
                    continue;
                }
                if graph.events.len() >= MAX_EVENTS {
                    graph.limited = true;
                    break 'lanes;
                }
                let lane = graph.events.len();
                lanes.insert(index, lane);
                graph.events.push(SequenceEvent {
                    kind: entries.get(&index).copied().unwrap_or(Function),
                    lane,
                    site: entry.site.clone(),
                    api: String::new(),
                    argument: String::new(),
                    via: Vec::new(),
                    initializers: Vec::new(),
                    uncertain: false,
                });
                let mut seen = HashSet::from([index]);
                let mut stack = vec![(index, 0)];
                let mut via = Vec::new();
                while let Some((caller, next)) = stack.last_mut() {
                    if stopped() {
                        return None;
                    }
                    let f = &functions[*caller];
                    let Some(op) = f.operations.get(*next) else {
                        stack.pop();
                        via.pop();
                        continue;
                    };
                    *next += 1;
                    visits += 1;
                    if visits > MAX_VISITS || graph.events.len() >= MAX_EVENTS {
                        graph.limited = true;
                        break 'lanes;
                    }
                    if let Some(kind) = op.kind {
                        placed.insert(*caller);
                        let queue = matches!(kind, Send | Receive);
                        let mut initializers = Vec::new();
                        let mut uncertain = op.indirect;
                        let id = graph.events.len();
                        for target in &op.targets {
                            if let Some(alias) = f.initializer(target) {
                                uncertain = true;
                                initializers.push(f.at(alias.span.start));
                                for candidate in &alias.targets {
                                    if !queue || !f.local(candidate) {
                                        sites.push((id, candidate));
                                    }
                                }
                            } else if target.symbol.is_none() || (queue && f.local(target)) {
                                uncertain = true;
                            } else {
                                sites.push((id, target));
                            }
                        }
                        graph.events.push(SequenceEvent {
                            kind,
                            lane,
                            site: f.at(op.position),
                            api: op.api.clone(),
                            argument: op.argument.clone(),
                            via: via.clone(),
                            uncertain,
                            initializers,
                        });
                    } else if registered
                        && let Some(callee) =
                            op.targets.first().and_then(|r| definition(&definitions, r))
                        && !entries.contains_key(&callee)
                        && seen.insert(callee)
                    {
                        if stack.len() >= MAX_CALL_DEPTH {
                            graph.limited = true;
                            continue;
                        }
                        via.push(f.at(op.position));
                        stack.push((callee, 0));
                    }
                }
            }
        }
        graph.connect(&sites, &definitions, &lanes, &stopped)?;
        Some(graph)
    }

    fn connect(
        &mut self,
        sites: &[(NodeId, &Reference)],
        definitions: &Definitions<'_>,
        lanes: &HashMap<usize, NodeId>,
        stopped: &impl Fn() -> bool,
    ) -> Option<()> {
        use SequenceKind::*;
        let mut sends = HashMap::<&Symbol, Vec<NodeId>>::new();
        for &(id, target) in sites {
            if self.events[id].kind == Send
                && let Some(symbol) = &target.symbol
            {
                sends.entry(symbol).or_default().push(id);
            }
        }
        let mut seen = HashSet::new();
        for &(id, target) in sites {
            if stopped() {
                return None;
            }
            let kind = self.events[id].kind;
            let peers = match kind {
                Receive => target
                    .symbol
                    .as_ref()
                    .and_then(|symbol| sends.get(symbol))
                    .map(Vec::as_slice),
                CreateTask | Register => definition(definitions, target)
                    .and_then(|index| lanes.get(&index))
                    .map(std::slice::from_ref),
                _ => None,
            };
            for &peer in peers.unwrap_or_default() {
                let (from, to) = if kind == Receive {
                    (peer, id)
                } else {
                    (id, peer)
                };
                if !seen.insert((from, to)) {
                    continue;
                }
                if self.links.len() >= MAX_LINKS {
                    self.limited = true;
                    return Some(());
                }
                self.links.push(SequenceLink {
                    from,
                    to,
                    symbol: target.name.clone(),
                    indirect: self.events[from].uncertain || self.events[to].uncertain,
                });
            }
        }
        Some(())
    }
}
