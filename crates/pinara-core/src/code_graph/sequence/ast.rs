//! Only AST calls with a direct callee qualify. In particular, addresses in
//! call hierarchy results, comments and disabled preprocessor arms are not calls.
use super::*;
use crate::code_graph::flow::{Source, children, function_body, range};
use crate::lsp_features::parse_lsp_range;
use crate::{LspPositionEncoding, LspRange, file_uri_to_path};
use serde_json::Value;

#[derive(Debug)]
pub struct Reference {
    pub position: LspPosition,
    pub(super) name: String,
    pub(super) symbol: Option<Symbol>,
    pub(super) declaration: Option<LspPosition>,
}

impl Reference {
    fn new(name: &str, position: LspPosition) -> Self {
        Self {
            position,
            name: name.to_owned(),
            symbol: None,
            declaration: None,
        }
    }

    /// clangd can report both the macro and the expanded symbol at a token.
    /// Never use the first response or the spelling alone as the identity.
    pub fn resolve(&mut self, path: &Path, response: &Value) -> Result<()> {
        let items = match response {
            Value::Array(items) => items.as_slice(),
            Value::Object(_) => std::slice::from_ref(response),
            Value::Null => return Ok(()),
            _ => return Err(FlowError::Invalid),
        };
        let mut matches = items.iter().filter(|item| item["name"] == self.name);
        let Some(item) = matches.next().filter(|_| matches.next().is_none()) else {
            return Ok(());
        };
        let Some(usr) = item["usr"].as_str().filter(|usr| !usr.is_empty()) else {
            return Ok(());
        };
        // File-local USRs can contain only the basename. Two same-named
        // translation units, or two copies of a static header, are distinct.
        let local = !usr.starts_with("c:@") || usr.contains("@aN");
        self.symbol = Some(Symbol {
            usr: usr.to_owned(),
            file: local.then(|| FilePathKey::from_path(path)),
        });
        let decl = &item["declarationRange"];
        if let Some(file) = decl["uri"].as_str().and_then(file_uri_to_path)
            && FilePathKey::from_path(&file) == FilePathKey::from_path(path)
        {
            self.declaration = parse_lsp_range(&decl["range"]).map(|span| span.start);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Alias {
    pub span: LspRange,
    pub name: String,
    pub targets: Vec<Reference>,
}

#[derive(Debug)]
pub(super) struct Operation {
    pub position: LspPosition,
    pub api: String,
    pub argument: String,
    pub kind: Option<SequenceKind>,
    pub targets: Vec<Reference>,
    pub indirect: bool,
}

#[derive(Debug)]
pub struct SequenceFunction {
    pub(super) site: SequenceSite,
    pub(super) scope: LspRange,
    pub unmapped: usize,
    pub(super) entry: Reference,
    pub(super) operations: Vec<Operation>,
    pub(super) aliases: Vec<Alias>,
}

type Result<T> = std::result::Result<T, FlowError>;

impl SequenceFunction {
    pub fn from_ast(
        path: &Path,
        position: LspPosition,
        ast: &Value,
        text: &str,
        encoding: LspPositionEncoding,
        stopped: impl Fn() -> bool,
    ) -> Result<Self> {
        if stopped() {
            return Err(FlowError::Interrupted);
        }
        let (body, source) = function_body(ast, LspRange::new(position, position), text, encoding)?;
        source.slice(source.body)?;
        let name = detail(ast).ok_or(FlowError::NoBody)?;
        let mut function = Self {
            site: SequenceSite {
                path: path.to_owned(),
                function: name.to_owned(),
                position,
            },
            entry: Reference::new(name, position),
            scope: range(ast)?,
            unmapped: 0,
            operations: Vec::new(),
            aliases: Vec::new(),
        };
        let mut pending = vec![body];
        while let Some(node) = pending.pop() {
            if stopped() {
                return Err(FlowError::Interrupted);
            }
            // Nested definitions and unevaluated expressions do not execute
            // as part of the enclosing function.
            match node["kind"].as_str() {
                Some(
                    "Lambda"
                    | "CXXRecord"
                    | "Function"
                    | "CXXMethod"
                    | "UnaryExprOrTypeTrait"
                    | "CXXNoexcept",
                ) => continue,
                Some("Call") => match operation(node, &source) {
                    Ok(Some(op)) => function.operations.push(op),
                    Ok(None) => {}
                    Err(FlowError::Unsupported) => function.unmapped += 1,
                    Err(err) => return Err(err),
                },
                Some("Var") => {
                    if let Some(name) = detail(node)
                        && let Some(value) =
                            children(node)?.last().filter(|v| v["role"] == "expression")
                        && node.get("range").is_some()
                    {
                        let targets = references(value, &source, false)?;
                        if !targets.is_empty() {
                            function.aliases.push(Alias {
                                name: name.to_owned(),
                                span: range(node)?,
                                targets,
                            });
                        }
                    }
                }
                _ => {}
            }
            pending.extend(children(node)?.iter().rev());
        }
        function.operations.sort_by_key(|op| op.position);
        let arguments = function
            .operations
            .iter()
            .filter(|op| op.kind.is_some())
            .flat_map(|op| op.targets.iter().map(|r| &r.name))
            .collect::<HashSet<_>>();
        function
            .aliases
            .retain(|alias| arguments.contains(&alias.name));
        Ok(function)
    }

    pub fn references_mut(&mut self) -> impl Iterator<Item = &mut Reference> {
        std::iter::once(&mut self.entry)
            .chain(self.operations.iter_mut().flat_map(|op| &mut op.targets))
            .chain(self.aliases.iter_mut().flat_map(|alias| &mut alias.targets))
    }
}

fn detail(node: &Value) -> Option<&str> {
    node["detail"].as_str().filter(|name| !name.is_empty())
}

// Strip only wrappers that preserve the referenced object. A field, an
// indexed element, an indirect call or a dereference is not its base object.
fn unwrap(mut node: &Value, function: bool) -> Result<&Value> {
    loop {
        match node["kind"].as_str() {
            Some("ImplicitCast") if function && detail(node) == Some("LValueToRValue") => break,
            Some(
                "ImplicitCast" | "Paren" | "CStyleCast" | "CXXStaticCast" | "CXXReinterpretCast",
            ) => {}
            Some("UnaryOperator") if function && detail(node) == Some("&") => {}
            _ => break,
        }
        let Some(inner) = children(node)?.iter().find(|n| n["role"] == "expression") else {
            break;
        };
        node = inner;
    }
    Ok(node)
}

fn references(node: &Value, source: &Source<'_>, function: bool) -> Result<Vec<Reference>> {
    let mut targets = Vec::new();
    let mut pending = vec![node];
    while let Some(value) = pending.pop() {
        let value = unwrap(value, function)?;
        if value["kind"] == "ConditionalOperator" {
            pending.extend(children(value)?.iter().skip(1).rev());
        } else if value["kind"] == "DeclRef"
            && let Some(name) = detail(value)
            && value.get("range").is_some()
        {
            let span = range(value)?;
            if span.start < source.body.start || span.end > source.body.end {
                return Err(FlowError::Invalid);
            }
            if let Some(position) = source.identifier(span, name)? {
                targets.push(Reference::new(name, position));
            }
        }
    }
    Ok(targets)
}

fn api_kind(name: &str, argc: usize) -> Option<(SequenceKind, usize)> {
    use SequenceKind::*;
    Some(match name {
        "xQueueSend"
        | "xQueueSendToFront"
        | "xQueueSendToBack"
        | "xQueueGenericSend"
        | "xQueueSendFromISR"
        | "xQueueSendToFrontFromISR"
        | "xQueueSendToBackFromISR"
        | "xQueueGenericSendFromISR"
        | "xQueueOverwrite"
        | "xQueueOverwriteFromISR"
        | "osMessagePut"
        | "osMessageQueuePut" => (Send, 0),
        "xQueueReceive" | "xQueueReceiveFromISR" | "osMessageGet" | "osMessageQueueGet" => {
            (Receive, 0)
        }
        "xTaskCreate"
        | "xTaskCreateStatic"
        | "xTaskCreatePinnedToCore"
        | "xTaskCreateStaticPinnedToCore"
        | "osThreadNew" => (CreateTask, 0),
        "xTimerCreate" | "xTimerCreateStatic" => (Register, 4),
        "osTimerNew" => (Register, 0),
        "esp_event_handler_register" | "esp_event_handler_instance_register" => (Register, 2),
        "register_callback" | "registerCallback" | "RegisterCallback" => {
            (Register, argc.checked_sub(1)?)
        }
        _ if name.starts_with("HAL_")
            && name.contains("_Register")
            && name.ends_with("Callback") =>
        {
            (Register, argc.checked_sub(1)?)
        }
        _ => return None,
    })
}

fn operation(node: &Value, source: &Source<'_>) -> Result<Option<Operation>> {
    let Some((callee, args)) = children(node)?.split_first() else {
        return Ok(None);
    };
    let direct = unwrap(callee, true)?;
    let Some(name) = detail(direct).filter(|_| direct["kind"] == "DeclRef") else {
        return Ok(None);
    };
    let kind = api_kind(name, args.len());
    if node.get("range").is_none() {
        return if kind.is_some() {
            Err(FlowError::Unsupported)
        } else {
            Ok(None)
        };
    }
    let span = range(node)?;
    if span.start < source.body.start || span.end > source.body.end {
        return Err(FlowError::Invalid);
    }
    let text = source.slice(span)?;
    let Some((kind, index)) = kind else {
        let targets = references(callee, source, true)?;
        return Ok((!targets.is_empty()).then(|| Operation {
            position: span.start,
            api: name.to_owned(),
            kind: None,
            argument: String::new(),
            targets,
            indirect: false,
        }));
    };
    let Some(arg) = args.get(index) else {
        return Ok(None);
    };
    let function = matches!(kind, SequenceKind::CreateTask | SequenceKind::Register);
    let targets = references(arg, source, function)?;
    let indirect = unwrap(arg, function)?["kind"] != "DeclRef" || targets.len() != 1;
    let argument = if arg.get("range").is_some() {
        let arg = range(arg)?;
        if arg.start < span.start || arg.end > span.end {
            return Err(FlowError::Invalid);
        }
        source.slice(arg)?
    } else if let [target] = &targets[..] {
        &target.name
    } else {
        text
    };
    // FreeRTOS spells xQueueSend as a macro over xQueueGenericSend. Only
    // preserve that spelling after the expanded callee has been verified.
    let spelling = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    // FreeRTOS implements semaphore operations using queue internals.
    // They do not establish a message transfer between these sites.
    if spelling.starts_with("xSemaphore") {
        return Ok(None);
    }
    let api = if api_kind(spelling, args.len()).is_some_and(|(k, _)| k == kind) {
        spelling
    } else {
        name
    };
    Ok(Some(Operation {
        position: span.start,
        api: api.to_owned(),
        kind: Some(kind),
        argument: argument
            .chars()
            .take(120)
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        targets,
        indirect,
    }))
}
