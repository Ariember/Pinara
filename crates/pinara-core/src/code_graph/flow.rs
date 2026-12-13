//! Statement-level control flow of one clangd definition. Positions are in the
//! same encoding and document revision as the AST, including unsaved edits.
use std::collections::HashMap;

use serde_json::Value;

use super::NodeId;
use crate::lsp_features::parse_lsp_range;
use crate::{LineIndex, LspPosition, LspPositionEncoding, LspRange};

pub const MAX_FLOW_NODES: usize = 512;
const MAX_DEPTH: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowKind {
    Entry,
    Exit,
    Statement,
    If,
    Switch,
    Case,
    Loop,
    Return,
    Break,
    Continue,
    Goto,
    Label,
}

#[derive(Clone, Debug)]
pub struct FlowNode {
    pub kind: FlowKind,
    pub position: LspPosition,
    pub text: String,
    /// An expanded statement has no independent spelling in the document.
    pub expansion: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowBranch {
    Next,
    True,
    False,
    Case,
    NoMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowEdge {
    pub from: NodeId,
    pub to: NodeId,
    pub branch: FlowBranch,
}

#[derive(Debug, Default)]
pub struct ControlFlow {
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowError {
    NoBody,
    Invalid,
    Unsupported,
    Limit,
    Interrupted,
}

type Result<T> = std::result::Result<T, FlowError>;
type Pending = Vec<(NodeId, FlowBranch)>;

#[derive(Clone, Copy)]
struct Site<'a> {
    start: LspPosition,
    text: &'a str,
    expansion: bool,
}

pub(super) struct Source<'a> {
    text: &'a str,
    index: LineIndex,
    encoding: LspPositionEncoding,
    pub(super) body: LspRange,
}

impl<'a> Source<'a> {
    fn offset(&self, position: LspPosition) -> Result<usize> {
        let offset = self
            .index
            .lsp_position_to_byte_offset(self.text, position, self.encoding);
        // The editor clamps invalid server positions. Clamping would silently
        // attach a statement to a different token here.
        (self
            .index
            .byte_offset_to_lsp_position(self.text, offset, self.encoding)
            == position)
            .then_some(offset)
            .ok_or(FlowError::Invalid)
    }

    pub(super) fn slice(&self, range: LspRange) -> Result<&'a str> {
        self.text
            .get(self.offset(range.start)?..self.offset(range.end)?)
            .filter(|s| !s.is_empty())
            .ok_or(FlowError::Invalid)
    }

    /// A C++ DeclRef can cover a qualified name. Ask clangd about the
    /// identifier after the last qualifier in the negotiated encoding.
    pub(super) fn identifier(&self, span: LspRange, name: &str) -> Result<Option<LspPosition>> {
        let Some(prefix) = self.slice(span)?.strip_suffix(name) else {
            return Ok(None);
        };
        let offset = self.offset(span.start)? + prefix.len();
        Ok(Some(self.index.byte_offset_to_lsp_position(
            self.text,
            offset,
            self.encoding,
        )))
    }

    fn site(&self, node: &Value, parent: Site<'a>) -> Result<Site<'a>> {
        if node.get("range").is_none() {
            // A macro expanding to several siblings need not have any mapped
            // parent other than the enclosing block. Its opening brace is not
            // the invocation and must not be offered as a jump target.
            if parent.text.starts_with('{') && !parent.expansion {
                return Err(FlowError::Unsupported);
            }
            return Ok(Site {
                expansion: true,
                ..parent
            });
        }
        let span = range(node)?;
        if span.start < self.body.start || span.end > self.body.end {
            return Err(FlowError::Invalid);
        }
        Ok(Site {
            start: span.start,
            text: self.slice(span)?,
            expansion: false,
        })
    }
}

pub(super) fn range(node: &Value) -> Result<LspRange> {
    parse_lsp_range(&node["range"])
        .filter(|r| r.start < r.end)
        .ok_or(FlowError::Invalid)
}

pub(super) fn children(node: &Value) -> Result<&[Value]> {
    match node.get("children") {
        Some(Value::Array(items)) => Ok(items),
        None => Ok(&[]),
        _ => Err(FlowError::Invalid),
    }
}

fn kind(node: &Value) -> Result<&str> {
    node["kind"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(FlowError::Invalid)
}

fn next(id: NodeId) -> Pending {
    vec![(id, FlowBranch::Next)]
}

// Each scope owns its break statements. A continue inside a switch belongs
// to the closest enclosing loop, even across another nested switch.
#[derive(Default)]
struct Scope {
    switch: Option<NodeId>,
    has_default: bool,
    breaks: Pending,
    continues: Pending,
}

struct Builder<'a> {
    source: Source<'a>,
    graph: ControlFlow,
    scopes: Vec<Scope>,
    returns: Pending,
    labels: HashMap<String, NodeId>,
    gotos: Vec<(NodeId, String)>,
    stopped: &'a dyn Fn() -> bool,
}

pub(super) fn function_body<'a, 't>(
    ast: &'a Value,
    selection: LspRange,
    text: &'t str,
    encoding: LspPositionEncoding,
) -> Result<(&'a Value, Source<'t>)> {
    if ast.is_null() {
        return Err(FlowError::NoBody);
    }
    if ast["role"] != "declaration"
        || !matches!(
            kind(ast)?,
            "Function" | "CXXMethod" | "CXXConstructor" | "CXXDestructor" | "CXXConversion"
        )
    {
        return Err(FlowError::NoBody);
    }
    let function = range(ast)?;
    let Some(body) = children(ast)?.iter().find(|n| n["role"] == "statement") else {
        return Err(FlowError::NoBody);
    };
    if kind(body)? != "Compound" {
        return Err(FlowError::Unsupported);
    }
    let span = range(body)?;
    if selection.start < function.start || selection.end > span.start || span.end > function.end {
        return Err(FlowError::Invalid);
    }
    let source = Source {
        text,
        index: LineIndex::new(text),
        encoding,
        body: span,
    };
    Ok((body, source))
}

impl ControlFlow {
    pub fn from_ast(
        ast: &Value,
        selection: LspRange,
        text: &str,
        encoding: LspPositionEncoding,
        stopped: impl Fn() -> bool,
    ) -> Result<Self> {
        if stopped() {
            return Err(FlowError::Interrupted);
        }
        let (body, source) = function_body(ast, selection, text, encoding)?;
        let span = source.body;
        let body_site = Site {
            start: span.start,
            text: source.slice(span)?,
            expansion: false,
        };
        let name = Site {
            start: selection.start,
            text: source.slice(selection)?,
            expansion: false,
        };
        let mut b = Builder {
            source,
            graph: Self::default(),
            scopes: Vec::new(),
            returns: Vec::new(),
            labels: HashMap::new(),
            gotos: Vec::new(),
            stopped: &stopped,
        };
        let entry = b.emit(FlowKind::Entry, name, Vec::new())?;
        let mut pending = next(entry);
        for stmt in children(body)? {
            pending = b.statement(stmt, body_site, pending, 0)?;
        }
        pending.append(&mut b.returns);
        if !pending.is_empty() {
            let end = b.source.offset(span.end)?;
            let start = if body_site.text.ends_with('}') {
                b.source
                    .index
                    .byte_offset_to_lsp_position(text, end - 1, encoding)
            } else {
                span.start
            };
            b.emit(
                FlowKind::Exit,
                Site {
                    start,
                    text: "",
                    expansion: false,
                },
                pending,
            )?;
        }
        for (from, label) in b.gotos {
            let to = *b.labels.get(&label).ok_or(FlowError::Unsupported)?;
            b.graph.edges.push(FlowEdge {
                from,
                to,
                branch: FlowBranch::Next,
            });
        }
        b.graph.retain_reachable();
        Ok(b.graph)
    }

    // A label after a return may still be reachable. Prune only after all
    // switch and goto targets are known, including backward jumps.
    fn retain_reachable(&mut self) {
        let mut outgoing = vec![Vec::new(); self.nodes.len()];
        for edge in &self.edges {
            outgoing[edge.from].push(edge.to);
        }
        let mut keep = vec![false; self.nodes.len()];
        let mut work = vec![0];
        while let Some(id) = work.pop() {
            if !std::mem::replace(&mut keep[id], true) {
                work.extend_from_slice(&outgoing[id]);
            }
        }
        let mut index = vec![0; keep.len()];
        let mut count = 0;
        for (i, &kept) in keep.iter().enumerate() {
            index[i] = count;
            count += usize::from(kept);
        }
        let mut iter = keep.iter();
        self.nodes.retain(|_| *iter.next().unwrap());
        self.edges.retain_mut(|e| {
            if !keep[e.from] {
                return false;
            }
            e.from = index[e.from];
            e.to = index[e.to];
            true
        });
    }
}

impl<'a> Builder<'a> {
    fn emit(&mut self, kind: FlowKind, site: Site<'_>, incoming: Pending) -> Result<NodeId> {
        let id = self.graph.nodes.len();
        if id == MAX_FLOW_NODES {
            return Err(FlowError::Limit);
        }
        let mut chars = site.text.trim().chars();
        let mut text: String = chars.by_ref().take(240).collect();
        if chars.next().is_some() {
            text.push('…');
        }
        self.graph.nodes.push(FlowNode {
            kind,
            position: site.start,
            text: text.replace(['\n', '\r', '\t'], " "),
            expansion: site.expansion,
        });
        self.connect(incoming, id);
        Ok(id)
    }

    fn connect(&mut self, incoming: Pending, to: NodeId) {
        self.graph
            .edges
            .extend(
                incoming
                    .into_iter()
                    .map(|(from, branch)| FlowEdge { from, to, branch }),
            );
    }

    fn statement(
        &mut self,
        stmt: &Value,
        parent: Site<'a>,
        incoming: Pending,
        depth: usize,
    ) -> Result<Pending> {
        if (self.stopped)() {
            return Err(FlowError::Interrupted);
        }
        if depth >= MAX_DEPTH {
            return Err(FlowError::Limit);
        }
        let site = self.source.site(stmt, parent)?;
        let parts = children(stmt)?;
        let kind = kind(stmt)?;
        let depth = depth + 1;
        match kind {
            "Compound" if !parts.is_empty() => {
                let mut pending = incoming;
                for child in parts {
                    pending = self.statement(child, site, pending, depth)?;
                }
                Ok(pending)
            }
            "Attributed" => self.statement(
                parts.last().ok_or(FlowError::Invalid)?,
                site,
                incoming,
                depth,
            ),
            "If" => {
                let (then, otherwise) = self.if_arms(parts)?;
                let header = self.header(site, then)?;
                let id = self.emit(FlowKind::If, header, incoming)?;
                let mut exits = self.statement(then, site, vec![(id, FlowBranch::True)], depth)?;
                let other = vec![(id, FlowBranch::False)];
                if let Some(otherwise) = otherwise {
                    exits.extend(self.statement(otherwise, site, other, depth)?);
                } else {
                    exits.extend(other);
                }
                Ok(exits)
            }
            "While" | "For" | "CXXForRange" | "Do" => {
                self.loop_statement(kind, parts, site, incoming, depth)
            }
            "Switch" => {
                let body = parts
                    .last()
                    .filter(|_| parts.len() >= 2)
                    .ok_or(FlowError::Invalid)?;
                let id = self.emit(FlowKind::Switch, self.header(site, body)?, incoming)?;
                self.scopes.push(Scope {
                    switch: Some(id),
                    ..Scope::default()
                });
                // Execution starts at a case, never at the first unlabeled statement.
                let mut exits = self.statement(body, site, Vec::new(), depth)?;
                let scope = self.scopes.pop().unwrap();
                exits.extend(scope.breaks);
                if !scope.has_default {
                    exits.push((id, FlowBranch::NoMatch));
                }
                Ok(exits)
            }
            "Case" | "Default" | "Label" => {
                let body = parts.last().ok_or(FlowError::Invalid)?;
                let label = self.header(site, body)?;
                let mut incoming = incoming;
                let id = if kind == "Label" {
                    let name = label.text.split(':').next().unwrap_or("").trim();
                    let id = self.emit(FlowKind::Label, label, incoming)?;
                    if name.is_empty() || self.labels.insert(name.to_owned(), id).is_some() {
                        return Err(FlowError::Invalid);
                    }
                    id
                } else {
                    let scope = self
                        .scopes
                        .iter_mut()
                        .rev()
                        .find(|s| s.switch.is_some())
                        .ok_or(FlowError::Invalid)?;
                    scope.has_default |= kind == "Default";
                    incoming.push((scope.switch.unwrap(), FlowBranch::Case));
                    self.emit(FlowKind::Case, label, incoming)?
                };
                self.statement(body, site, next(id), depth)
            }
            "Goto" => {
                let id = self.emit(FlowKind::Goto, site, incoming)?;
                let name = site
                    .text
                    .strip_prefix("goto")
                    .ok_or(FlowError::Unsupported)?;
                self.gotos.push((
                    id,
                    skip_trivia(name).trim_end_matches(';').trim().to_owned(),
                ));
                Ok(Vec::new())
            }
            "Break" => {
                let id = self.emit(FlowKind::Break, site, incoming)?;
                self.scopes
                    .last_mut()
                    .ok_or(FlowError::Invalid)?
                    .breaks
                    .extend(next(id));
                Ok(Vec::new())
            }
            "Continue" => {
                let id = self.emit(FlowKind::Continue, site, incoming)?;
                self.scopes
                    .iter_mut()
                    .rev()
                    .find(|s| s.switch.is_none())
                    .ok_or(FlowError::Invalid)?
                    .continues
                    .extend(next(id));
                Ok(Vec::new())
            }
            "Return" => {
                let id = self.emit(FlowKind::Return, site, incoming)?;
                self.returns.extend(next(id));
                Ok(Vec::new())
            }
            "CXXThrow" | "Recovery" | "StmtExpr" => Err(FlowError::Unsupported),
            "Decl" | "Null" | "Compound" | "GCCAsm" | "MSAsm" => {
                Ok(next(self.emit(FlowKind::Statement, site, incoming)?))
            }
            _ if stmt["role"] == "expression" => {
                // Expressions are atomic. In particular, don't descend into a
                // lambda's body and connect its returns to the enclosing function.
                Ok(next(self.emit(FlowKind::Statement, site, incoming)?))
            }
            _ => Err(FlowError::Unsupported),
        }
    }

    fn header(&self, site: Site<'a>, body: &Value) -> Result<Site<'a>> {
        if body.get("range").is_none() || site.expansion {
            return Ok(Site {
                expansion: true,
                ..site
            });
        }
        let end = range(body)?.start;
        if end == site.start {
            return Ok(Site {
                expansion: true,
                ..site
            });
        }
        Ok(Site {
            text: self
                .source
                .slice(LspRange::new(site.start, end))?
                .trim_end(),
            ..site
        })
    }

    // clangd omits absent children. With C++ initializers there may be
    // several children preceding the arms, and an arm can itself be an expression.
    fn if_arms<'n>(&self, parts: &'n [Value]) -> Result<(&'n Value, Option<&'n Value>)> {
        let [.., before, last] = parts else {
            return Err(FlowError::Invalid);
        };
        if parts.len() == 2 && before["role"] == "expression" {
            return Ok((last, None));
        }
        if before["role"] == "statement" {
            return Ok((before, Some(last)));
        }
        if before.get("range").is_none() || last.get("range").is_none() {
            return Err(FlowError::Unsupported);
        }
        let gap = self
            .source
            .slice(LspRange::new(range(before)?.end, range(last)?.start))?;
        let gap = skip_trivia(gap);
        // An expression used as the then arm ends just before its semicolon.
        // The else keyword itself may lie behind preprocessor directives.
        if gap.starts_with(';') || gap.starts_with("else") {
            Ok((before, Some(last)))
        } else {
            Ok((last, None))
        }
    }

    fn loop_statement(
        &mut self,
        kind: &str,
        parts: &[Value],
        site: Site<'a>,
        incoming: Pending,
        depth: usize,
    ) -> Result<Pending> {
        self.scopes.push(Scope::default());
        let (mut exits, scope) = if kind == "Do" {
            let [body, condition] = parts else {
                return Err(FlowError::Invalid);
            };
            let first = self.graph.nodes.len();
            let mut test = self.statement(body, site, incoming, depth)?;
            let scope = self.scopes.pop().unwrap();
            test.extend(scope.continues.iter().copied());
            let cond = self.source.site(condition, site)?;
            let id = self.emit(FlowKind::Loop, cond, test)?;
            let (repeat, done) = loop_branches(id, Some(condition));
            self.connect(repeat, first);
            (done, scope)
        } else {
            let (body, header) = parts.split_last().ok_or(FlowError::Invalid)?;
            let [init, condition, update] = if kind == "For" {
                self.for_parts(site, header)?
            } else {
                [None, Some(header.last().ok_or(FlowError::Invalid)?), None]
            };
            let mut incoming = incoming;
            if let Some(init) = init {
                incoming = self.statement(init, site, incoming, depth)?;
            }
            let test = match (kind, condition) {
                ("For", Some(cond)) => self.source.site(cond, site)?,
                _ => self.header(site, body)?,
            };
            let id = self.emit(FlowKind::Loop, test, incoming)?;
            let (enter, done) = if kind == "CXXForRange" {
                (vec![(id, FlowBranch::True)], vec![(id, FlowBranch::False)])
            } else {
                loop_branches(id, condition)
            };
            let mut pending = self.statement(body, site, enter, depth)?;
            let scope = self.scopes.pop().unwrap();
            pending.extend(scope.continues.iter().copied());
            if let Some(step) = update {
                pending = self.statement(step, site, pending, depth)?;
            }
            self.connect(pending, id);
            (done, scope)
        };
        exits.extend(scope.breaks);
        Ok(exits)
    }

    // Assign only the AST children to slots. Separators can occur in gaps
    // or at the end of a DeclStmt. Never split a string or an expression on ';'.
    fn for_parts<'n>(&self, site: Site<'a>, parts: &'n [Value]) -> Result<[Option<&'n Value>; 3]> {
        let mut slots = [None; 3];
        let mut slot = 0;
        let begin = self.source.offset(site.start)?;
        let mut cursor = begin;
        for part in parts {
            let span = range(part)?;
            let start = self.source.offset(span.start)?;
            if start < cursor {
                // A condition declaration also supplies an implicit conversion.
                if slot == 1 && slots[1].is_some() {
                    continue;
                }
                return Err(FlowError::Invalid);
            }
            let mut gap = &self.source.text[cursor..start];
            if cursor == begin {
                let keyword = gap.strip_prefix("for").ok_or(FlowError::Unsupported)?;
                gap = skip_trivia(keyword)
                    .strip_prefix('(')
                    .ok_or(FlowError::Unsupported)?;
            }
            while let Some(rest) = skip_trivia(gap).strip_prefix(';') {
                slot += 1;
                gap = rest;
            }
            if !skip_trivia(gap).is_empty() || slot > 2 || slots[slot].replace(part).is_some() {
                return Err(FlowError::Unsupported);
            }
            cursor = self.source.offset(span.end)?;
            if self.source.text[..cursor].ends_with(';') {
                slot += 1;
            }
        }
        Ok(slots)
    }
}

fn skip_trivia(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix("/*").and_then(|s| s.split_once("*/")) {
            text = rest.1;
        } else if text.starts_with("//") {
            text = text.split_once('\n').map_or("", |(_, rest)| rest);
        } else {
            return text;
        }
    }
}

fn loop_branches(id: NodeId, condition: Option<&Value>) -> (Pending, Pending) {
    let mut value = condition;
    while let Some(node) = value {
        if matches!(
            node["kind"].as_str(),
            Some("ImplicitCast" | "Paren" | "Constant")
        ) {
            value = node["children"].get(0);
            continue;
        }
        if matches!(
            node["kind"].as_str(),
            Some("IntegerLiteral" | "CXXBoolLiteral")
        ) {
            match node["detail"].as_str() {
                Some("0" | "false") => return (Vec::new(), next(id)),
                Some("1" | "true") => return (next(id), Vec::new()),
                _ => {}
            }
        }
        break;
    }
    if condition.is_none() {
        (next(id), Vec::new())
    } else {
        (vec![(id, FlowBranch::True)], vec![(id, FlowBranch::False)])
    }
}
