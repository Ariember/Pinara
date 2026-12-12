//! Recursive-descent LaTeX mathematical expression parser.

use super::ast::{
    AccentKind, Delimiter, FracStyle, LimitsMode, MathFontVariant, MathNode, MatrixKind, OpKind,
    StyleOverride,
};
use super::symbols::{lookup_big_op, lookup_operator_name, lookup_symbol};

/// Parses a LaTeX math string into a [`MathNode`] AST.
///
/// Never panics on malformed or partial input — gracefully recovers and preserves
/// unrecognized commands so live editing never breaks rendering.
pub fn parse_latex(input: &str) -> MathNode {
    let mut parser = LatexParser::new(input);
    let nodes = parser.parse_sequence(&[]);
    collapse_row(nodes)
}

fn collapse_row(mut nodes: Vec<MathNode>) -> MathNode {
    if nodes.len() == 1 {
        nodes.remove(0)
    } else {
        MathNode::Row(nodes)
    }
}

struct LatexParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> LatexParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek_char() {
            if ch.is_whitespace() {
                self.bump_char();
            } else if ch == '%' {
                // LaTeX line comment
                while let Some(c) = self.bump_char() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.rest().starts_with(prefix)
    }

    fn peek_command_name(&self) -> Option<&'a str> {
        let r = self.rest();
        if !r.starts_with('\\') {
            return None;
        }
        let after = &r[1..];
        let mut iter = after.char_indices();
        let (_, first) = iter.next()?;
        if first.is_ascii_alphabetic() {
            let mut end = first.len_utf8();
            for (idx, ch) in iter {
                if ch.is_ascii_alphabetic() {
                    end = idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            Some(&after[..end])
        } else {
            Some(&after[..first.len_utf8()])
        }
    }

    fn read_command_name(&mut self) -> Option<&'a str> {
        let name = self.peek_command_name()?;
        self.pos += 1 + name.len();
        Some(name)
    }

    fn parse_sequence(&mut self, stop_tokens: &[&str]) -> Vec<MathNode> {
        let mut nodes = Vec::new();
        loop {
            self.skip_ws();
            if self.pos >= self.src.len() {
                break;
            }
            if stop_tokens.iter().any(|tok| self.is_at_stop(tok)) {
                break;
            }
            if self.peek_char() == Some('}') {
                break;
            }

            let prev_pos = self.pos;
            if let Some(atom) = self.parse_scripted_atom() {
                nodes.push(atom);
            } else if self.pos == prev_pos {
                // Guarantee forward progress on any stray character.
                self.bump_char();
            }
        }
        nodes
    }

    fn is_at_stop(&self, tok: &str) -> bool {
        if let Some(cmd) = tok.strip_prefix('\\') {
            self.peek_command_name() == Some(cmd)
        } else {
            self.starts_with(tok)
        }
    }

    fn parse_scripted_atom(&mut self) -> Option<MathNode> {
        let mut base = self.parse_atom()?;

        let mut sub: Option<MathNode> = None;
        let mut sup: Option<MathNode> = None;

        loop {
            self.skip_ws();
            // Handle `\limits` / `\nolimits` right after a BigOp
            if matches!(self.peek_command_name(), Some("limits" | "nolimits")) {
                let cmd = self.read_command_name().unwrap_or("");
                if let MathNode::BigOp {
                    limits_override, ..
                } = &mut base
                {
                    *limits_override = if cmd == "limits" {
                        LimitsMode::AboveBelow
                    } else {
                        LimitsMode::Side
                    };
                }
                continue;
            }

            match self.peek_char() {
                Some('_') => {
                    self.bump_char();
                    let arg = self.parse_required_arg();
                    sub = Some(arg);
                }
                Some('^') => {
                    self.bump_char();
                    let arg = self.parse_required_arg();
                    sup = Some(arg);
                }
                Some('\'') => {
                    // Prime shorthand: `f'` -> `f^{\prime}`, `f''` -> `f^{\prime\prime}`
                    let mut primes = String::new();
                    while self.peek_char() == Some('\'') {
                        self.bump_char();
                        primes.push('′');
                    }
                    let prime_node = MathNode::Symbol {
                        text: primes,
                        kind: OpKind::Ordinary,
                        italic: false,
                    };
                    sup = Some(match sup {
                        Some(existing) => MathNode::Row(vec![existing, prime_node]),
                        None => prime_node,
                    });
                }
                _ => break,
            }
        }

        if sub.is_some() || sup.is_some() {
            Some(MathNode::Script {
                base: Box::new(base),
                sub: sub.map(Box::new),
                sup: sup.map(Box::new),
            })
        } else {
            Some(base)
        }
    }

    fn parse_atom(&mut self) -> Option<MathNode> {
        self.skip_ws();
        let ch = self.peek_char()?;

        if ch == '{' {
            self.bump_char();
            let inner = self.parse_sequence(&[]);
            if self.peek_char() == Some('}') {
                self.bump_char();
            }
            return Some(collapse_row(inner));
        }

        if ch == '\\' {
            return self.parse_command();
        }

        // Numbers (including decimal digits)
        if ch.is_ascii_digit() {
            let start = self.pos;
            while let Some(c) = self.peek_char() {
                if c.is_ascii_digit()
                    || (c == '.' && self.rest()[1..].starts_with(|n: char| n.is_ascii_digit()))
                {
                    self.bump_char();
                } else {
                    break;
                }
            }
            return Some(MathNode::Number(self.src[start..self.pos].to_string()));
        }

        // Single Latin letter -> italic variable (split per-letter so `xy` = `x` `y`, matching TeX)
        if ch.is_ascii_alphabetic() {
            self.bump_char();
            return Some(MathNode::Ident(ch.to_string()));
        }

        // Bare CJK / non-ASCII prose inside math (e.g. `p(接收正确) = 1 - P`)
        if !ch.is_ascii() && is_cjk_or_ideograph(ch) {
            let start = self.pos;
            while let Some(c) = self.peek_char() {
                if !c.is_ascii() && is_cjk_or_ideograph(c) {
                    self.bump_char();
                } else {
                    break;
                }
            }
            return Some(MathNode::Text {
                content: self.src[start..self.pos].to_string(),
                is_operator_name: false,
            });
        }

        // ASCII operators, relations, delimiters & punctuation
        self.bump_char();
        let node = match ch {
            '+' => MathNode::Symbol {
                text: "+".into(),
                kind: OpKind::Binary,
                italic: false,
            },
            '-' => MathNode::Symbol {
                text: "−".into(), // true mathematical minus sign U+2212
                kind: OpKind::Binary,
                italic: false,
            },
            '*' => MathNode::Symbol {
                text: "∗".into(),
                kind: OpKind::Binary,
                italic: false,
            },
            '/' => MathNode::Symbol {
                text: "/".into(),
                kind: OpKind::Ordinary,
                italic: false,
            },
            '=' => MathNode::Symbol {
                text: "=".into(),
                kind: OpKind::Relation,
                italic: false,
            },
            '<' => MathNode::Symbol {
                text: "<".into(),
                kind: OpKind::Relation,
                italic: false,
            },
            '>' => MathNode::Symbol {
                text: ">".into(),
                kind: OpKind::Relation,
                italic: false,
            },
            '|' => MathNode::Symbol {
                text: "|".into(),
                kind: OpKind::Ordinary,
                italic: false,
            },
            ',' => MathNode::Symbol {
                text: ",".into(),
                kind: OpKind::Punctuation,
                italic: false,
            },
            ';' => MathNode::Symbol {
                text: ";".into(),
                kind: OpKind::Punctuation,
                italic: false,
            },
            ':' => MathNode::Symbol {
                text: ":".into(),
                kind: OpKind::Relation,
                italic: false,
            },
            '.' | '!' | '?' => MathNode::Symbol {
                text: ch.to_string(),
                kind: OpKind::Ordinary,
                italic: false,
            },
            '(' | '[' => MathNode::Symbol {
                text: ch.to_string(),
                kind: OpKind::Open,
                italic: false,
            },
            ')' | ']' => MathNode::Symbol {
                text: ch.to_string(),
                kind: OpKind::Close,
                italic: false,
            },
            '~' => MathNode::Space(0.33),
            other => MathNode::Symbol {
                text: other.to_string(),
                kind: OpKind::Ordinary,
                italic: false,
            },
        };
        Some(node)
    }

    fn parse_command(&mut self) -> Option<MathNode> {
        let cmd = self.read_command_name()?;

        // Explicit spacing commands
        match cmd {
            "," | "thinspace" => return Some(MathNode::Space(0.167)),
            ":" | ">" | "medspace" => return Some(MathNode::Space(0.222)),
            ";" | "thickspace" => return Some(MathNode::Space(0.278)),
            "!" | "negthinspace" => return Some(MathNode::Space(-0.167)),
            " " => return Some(MathNode::Space(0.30)),
            "enspace" => return Some(MathNode::Space(0.5)),
            "quad" => return Some(MathNode::Space(1.0)),
            "qquad" => return Some(MathNode::Space(2.0)),
            "hspace" => {
                let raw = self.parse_raw_braced_text();
                return Some(MathNode::Space(parse_tex_space_em(&raw)));
            }
            "\\" | "cr" => {
                // Skip optional spacing bracket like `\\[4pt]`
                self.skip_ws();
                if self.peek_char() == Some('[') {
                    let _ = self.parse_bracket_raw();
                }
                return Some(MathNode::Space(0.0));
            }
            "displaystyle" => return Some(MathNode::StyleSwitch(StyleOverride::Display)),
            "textstyle" => return Some(MathNode::StyleSwitch(StyleOverride::Text)),
            "scriptstyle" => return Some(MathNode::StyleSwitch(StyleOverride::Script)),
            "scriptscriptstyle" => return Some(MathNode::StyleSwitch(StyleOverride::ScriptScript)),
            // Ignore sizing prefixes gracefully (size adjustments)
            "big" | "bigl" | "bigr" | "bigm" | "Big" | "Bigl" | "Bigr" | "Bigm" | "bigg"
            | "biggl" | "biggr" | "biggm" | "Bigg" | "Biggl" | "Biggr" | "Biggm" => {
                return self.parse_atom();
            }
            "notag" | "nonumber" | "label" => {
                if cmd == "label" {
                    let _ = self.parse_raw_braced_text();
                }
                return Some(MathNode::Space(0.0));
            }
            "tag" => {
                let label = self.parse_raw_braced_text();
                return Some(MathNode::Row(vec![
                    MathNode::Space(1.5),
                    MathNode::Text {
                        content: format!("({label})"),
                        is_operator_name: false,
                    },
                ]));
            }
            _ => {}
        }

        // Fractions & binomials
        match cmd {
            "frac" | "cfrac" => {
                let num = self.parse_required_arg();
                let den = self.parse_required_arg();
                return Some(MathNode::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    style: FracStyle::Auto,
                });
            }
            "dfrac" => {
                let num = self.parse_required_arg();
                let den = self.parse_required_arg();
                return Some(MathNode::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    style: FracStyle::Display,
                });
            }
            "tfrac" => {
                let num = self.parse_required_arg();
                let den = self.parse_required_arg();
                return Some(MathNode::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    style: FracStyle::Text,
                });
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_required_arg();
                let den = self.parse_required_arg();
                return Some(MathNode::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    style: FracStyle::Binom,
                });
            }
            "sqrt" => {
                self.skip_ws();
                let index = if self.peek_char() == Some('[') {
                    let raw = self.parse_bracket_raw();
                    Some(Box::new(parse_latex(&raw)))
                } else {
                    None
                };
                let body = self.parse_required_arg();
                return Some(MathNode::Sqrt {
                    index,
                    body: Box::new(body),
                });
            }
            "boxed" | "fbox" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Boxed(Box::new(body)));
            }
            "left" => {
                let left = self.parse_delimiter();
                let inner = self.parse_sequence(&["\\right"]);
                let right = if self.peek_command_name() == Some("right") {
                    self.read_command_name();
                    self.parse_delimiter()
                } else {
                    Delimiter::None
                };
                return Some(MathNode::Delimited {
                    left,
                    right,
                    body: Box::new(collapse_row(inner)),
                });
            }
            "middle" => {
                let delim = self.parse_delimiter();
                let text = delimiter_fallback_text(delim);
                return Some(MathNode::Symbol {
                    text: text.into(),
                    kind: OpKind::Relation,
                    italic: false,
                });
            }
            "text" | "textrm" | "textbf" | "textit" | "mbox" | "hbox" => {
                let content = self.parse_raw_braced_text();
                return Some(MathNode::Text {
                    content,
                    is_operator_name: false,
                });
            }
            "operatorname" | "operatorname*" => {
                let content = self.parse_raw_braced_text();
                return Some(MathNode::Text {
                    content,
                    is_operator_name: true,
                });
            }
            "pmod" => {
                let arg = self.parse_required_arg();
                return Some(MathNode::Row(vec![
                    MathNode::Space(0.5),
                    MathNode::Symbol {
                        text: "(".into(),
                        kind: OpKind::Open,
                        italic: false,
                    },
                    MathNode::Text {
                        content: "mod".into(),
                        is_operator_name: true,
                    },
                    MathNode::Space(0.25),
                    arg,
                    MathNode::Symbol {
                        text: ")".into(),
                        kind: OpKind::Close,
                        italic: false,
                    },
                ]));
            }
            // Font style commands
            "mathrm" | "rm" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Roman,
                    body: Box::new(body),
                });
            }
            "mathit" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Italic,
                    body: Box::new(body),
                });
            }
            "mathbf" | "bf" | "boldsymbol" | "bm" | "symbf" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Bold,
                    body: Box::new(body),
                });
            }
            "mathbb" | "Bbb" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Blackboard,
                    body: Box::new(body),
                });
            }
            "mathcal" | "mathscr" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Calligraphic,
                    body: Box::new(body),
                });
            }
            "mathsf" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Sans,
                    body: Box::new(body),
                });
            }
            "mathtt" => {
                let body = self.parse_required_arg();
                return Some(MathNode::Styled {
                    variant: MathFontVariant::Monospace,
                    body: Box::new(body),
                });
            }
            "color" | "textcolor" => {
                // Consume color name argument and render body cleanly.
                let _color = self.parse_raw_braced_text();
                if cmd == "textcolor" {
                    return Some(self.parse_required_arg());
                }
                return Some(MathNode::Space(0.0));
            }
            // Over/under annotations
            "overset" | "stackrel" => {
                let over = self.parse_required_arg();
                let base = self.parse_required_arg();
                return Some(MathNode::OverUnder {
                    base: Box::new(base),
                    over: Some(Box::new(over)),
                    under: None,
                });
            }
            "underset" => {
                let under = self.parse_required_arg();
                let base = self.parse_required_arg();
                return Some(MathNode::OverUnder {
                    base: Box::new(base),
                    over: None,
                    under: Some(Box::new(under)),
                });
            }
            // Accents & bars
            "hat" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Hat,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "widehat" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::WideHat,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "tilde" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Tilde,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "widetilde" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::WideTilde,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "bar" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Bar,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "overline" | "overbrace" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Overline,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "underline" | "underbrace" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Underline,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "vec" | "overrightarrow" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Vec,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "dot" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::Dot,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            "ddot" => {
                return Some(MathNode::Accent {
                    kind: AccentKind::DDot,
                    body: Box::new(self.parse_required_arg()),
                });
            }
            // Environments: `\begin{pmatrix} ... \end{pmatrix}`
            "begin" => {
                return Some(self.parse_environment());
            }
            // Negated relation helper `\not`
            "not" => {
                self.skip_ws();
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    return Some(MathNode::Symbol {
                        text: "≠".into(),
                        kind: OpKind::Relation,
                        italic: false,
                    });
                }
                if let Some(next_cmd) = self.peek_command_name() {
                    let negated = match next_cmd {
                        "in" => Some("∉"),
                        "equiv" => Some("≢"),
                        "subset" => Some("⊄"),
                        "subseteq" => Some("⊈"),
                        "approx" => Some("≉"),
                        "sim" => Some("≁"),
                        "le" | "leq" => Some("≰"),
                        "ge" | "geq" => Some("≱"),
                        _ => None,
                    };
                    if let Some(sym) = negated {
                        self.read_command_name();
                        return Some(MathNode::Symbol {
                            text: sym.into(),
                            kind: OpKind::Relation,
                            italic: false,
                        });
                    }
                }
                return Some(MathNode::Symbol {
                    text: "¬".into(),
                    kind: OpKind::Prefix,
                    italic: false,
                });
            }
            _ => {}
        }

        // Big operators
        if let Some(big) = lookup_big_op(cmd) {
            return Some(MathNode::BigOp {
                symbol: big.symbol.to_string(),
                is_word: big.is_word,
                limits_default: big.limits_default,
                limits_override: LimitsMode::Auto,
            });
        }

        // Named upright operators
        if let Some(op_name) = lookup_operator_name(cmd) {
            return Some(MathNode::Text {
                content: op_name.to_string(),
                is_operator_name: true,
            });
        }

        // Standard symbols & Greek
        if let Some(sym) = lookup_symbol(cmd) {
            return Some(MathNode::Symbol {
                text: sym.glyph.to_string(),
                kind: sym.kind,
                italic: sym.italic,
            });
        }

        Some(MathNode::UnknownCommand(format!("\\{cmd}")))
    }

    fn parse_required_arg(&mut self) -> MathNode {
        self.skip_ws();
        match self.peek_char() {
            None | Some('}') | Some('&') => MathNode::Row(Vec::new()),
            Some('{') => {
                self.bump_char();
                let inner = self.parse_sequence(&[]);
                if self.peek_char() == Some('}') {
                    self.bump_char();
                }
                collapse_row(inner)
            }
            Some('\\') => {
                if matches!(
                    self.peek_command_name(),
                    Some("end" | "right" | "\\" | "cr")
                ) {
                    MathNode::Row(Vec::new())
                } else {
                    self.parse_command().unwrap_or(MathNode::Row(Vec::new()))
                }
            }
            Some(ch) if ch.is_ascii_digit() => {
                self.bump_char();
                MathNode::Number(ch.to_string())
            }
            Some(ch) if !ch.is_ascii() && is_cjk_or_ideograph(ch) => {
                self.bump_char();
                MathNode::Text {
                    content: ch.to_string(),
                    is_operator_name: false,
                }
            }
            Some(_) => self.parse_atom().unwrap_or(MathNode::Row(Vec::new())),
        }
    }

    fn parse_raw_braced_text(&mut self) -> String {
        self.skip_ws();
        if self.peek_char() != Some('{') {
            return self.bump_char().map(|c| c.to_string()).unwrap_or_default();
        }
        self.bump_char();
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(ch) = self.bump_char() {
            match ch {
                '{' => {
                    depth += 1;
                    out.push(ch);
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(ch);
                }
                '\\' => {
                    // Handle common escaped chars inside `\text{...}`
                    if let Some(next) = self.peek_char()
                        && matches!(next, '{' | '}' | '%' | '_' | '&' | '#' | '$' | ' ')
                    {
                        self.bump_char();
                        out.push(next);
                    } else {
                        out.push('\\');
                    }
                }
                other => out.push(other),
            }
        }
        out
    }

    fn parse_bracket_raw(&mut self) -> String {
        if self.peek_char() != Some('[') {
            return String::new();
        }
        self.bump_char();
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(ch) = self.bump_char() {
            match ch {
                '[' => {
                    depth += 1;
                    out.push(ch);
                }
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(ch);
                }
                other => out.push(other),
            }
        }
        out
    }

    fn parse_delimiter(&mut self) -> Delimiter {
        self.skip_ws();
        if self.peek_char() == Some('\\') {
            let cmd = self.read_command_name().unwrap_or("");
            return match cmd {
                "{" | "lbrace" => Delimiter::BraceLeft,
                "}" | "rbrace" => Delimiter::BraceRight,
                "|" | "Vert" | "lVert" | "rVert" => Delimiter::DoublePipe,
                "vert" | "lvert" | "rvert" => Delimiter::Pipe,
                "langle" => Delimiter::AngleLeft,
                "rangle" => Delimiter::AngleRight,
                "lfloor" => Delimiter::FloorLeft,
                "rfloor" => Delimiter::FloorRight,
                "lceil" => Delimiter::CeilLeft,
                "rceil" => Delimiter::CeilRight,
                "backslash" => Delimiter::Backslash,
                _ => Delimiter::None,
            };
        }
        match self.bump_char() {
            Some('.') | None => Delimiter::None,
            Some('(') => Delimiter::ParenLeft,
            Some(')') => Delimiter::ParenRight,
            Some('[') => Delimiter::BracketLeft,
            Some(']') => Delimiter::BracketRight,
            Some('{') => Delimiter::BraceLeft,
            Some('}') => Delimiter::BraceRight,
            Some('|') => Delimiter::Pipe,
            Some('/') => Delimiter::Slash,
            Some('<') => Delimiter::AngleLeft,
            Some('>') => Delimiter::AngleRight,
            _ => Delimiter::None,
        }
    }

    fn parse_environment(&mut self) -> MathNode {
        let env_name = self.parse_raw_braced_text();
        let kind = match env_name.trim() {
            "pmatrix" | "pmatrix*" => MatrixKind::Paren,
            "bmatrix" | "bmatrix*" => MatrixKind::Bracket,
            "Bmatrix" | "Bmatrix*" => MatrixKind::Brace,
            "vmatrix" | "vmatrix*" => MatrixKind::Pipe,
            "Vmatrix" | "Vmatrix*" => MatrixKind::DoublePipe,
            "cases" | "dcases" | "rcases" => MatrixKind::Cases,
            "aligned" | "align" | "align*" | "split" | "eqnarray" | "eqnarray*" => {
                MatrixKind::Aligned
            }
            "gathered" | "gather" | "gather*" | "equation" | "equation*" => MatrixKind::Gathered,
            "array" => {
                // Consume column spec like `{cc|c}`
                self.skip_ws();
                if self.peek_char() == Some('{') {
                    let _ = self.parse_raw_braced_text();
                }
                MatrixKind::Plain
            }
            _ => MatrixKind::Plain,
        };

        let mut rows: Vec<Vec<MathNode>> = Vec::new();
        let mut current_row: Vec<MathNode> = Vec::new();

        loop {
            let cell_nodes = self.parse_sequence(&["&", "\\\\", "\\cr", "\\end"]);
            current_row.push(collapse_row(cell_nodes));

            self.skip_ws();
            if self.pos >= self.src.len() {
                break;
            }
            if self.starts_with("&") {
                self.bump_char();
                continue;
            }
            if matches!(self.peek_command_name(), Some("\\" | "cr")) {
                self.read_command_name();
                self.skip_ws();
                if self.peek_char() == Some('[') {
                    let _ = self.parse_bracket_raw();
                }
                rows.push(std::mem::take(&mut current_row));
                continue;
            }
            if self.peek_command_name() == Some("end") {
                self.read_command_name();
                let _closing_env = self.parse_raw_braced_text();
                break;
            }
            break;
        }

        // Drop a trailing completely empty row after final `\\`
        let row_is_empty = current_row
            .iter()
            .all(|n| matches!(n, MathNode::Row(v) if v.is_empty()));
        if !row_is_empty || rows.is_empty() {
            rows.push(current_row);
        }

        MathNode::Matrix { kind, rows }
    }
}

fn delimiter_fallback_text(delim: Delimiter) -> &'static str {
    match delim {
        Delimiter::None => "",
        Delimiter::ParenLeft => "(",
        Delimiter::ParenRight => ")",
        Delimiter::BracketLeft => "[",
        Delimiter::BracketRight => "]",
        Delimiter::BraceLeft => "{",
        Delimiter::BraceRight => "}",
        Delimiter::Pipe => "|",
        Delimiter::DoublePipe => "‖",
        Delimiter::AngleLeft => "⟨",
        Delimiter::AngleRight => "⟩",
        Delimiter::FloorLeft => "⌊",
        Delimiter::FloorRight => "⌋",
        Delimiter::CeilLeft => "⌈",
        Delimiter::CeilRight => "⌉",
        Delimiter::Slash => "/",
        Delimiter::Backslash => "\\",
    }
}

fn parse_tex_space_em(raw: &str) -> f32 {
    let s = raw.trim();
    if let Some(num) = s.strip_suffix("em") {
        num.trim().parse::<f32>().unwrap_or(0.5).clamp(-1.0, 4.0)
    } else if let Some(num) = s.strip_suffix("pt") {
        (num.trim().parse::<f32>().unwrap_or(6.0) / 12.0).clamp(-1.0, 4.0)
    } else if let Some(num) = s.strip_suffix("px") {
        (num.trim().parse::<f32>().unwrap_or(8.0) / 16.0).clamp(-1.0, 4.0)
    } else {
        0.5
    }
}

fn is_cjk_or_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bayes_boxed_equation() {
        let ast = parse_latex(
            r"\boxed{p(x_i \mid y) = \frac{p(y \mid x_i) q(x_i)}{\sum_{k=1}^{2} p(y \mid x_k) q(x_k)}}.",
        );
        match ast {
            MathNode::Row(items) => {
                assert!(matches!(items[0], MathNode::Boxed(_)));
                assert!(matches!(
                    items[1],
                    MathNode::Symbol { ref text, .. } if text == "."
                ));
            }
            other => panic!("expected Row([Boxed, .]), got {other:?}"),
        }
    }

    #[test]
    fn parses_chinese_inside_math_and_text_command() {
        let ast = parse_latex(r"p(\text{接收正确}) = 1 - P, \qquad p(接收错误) = P.");
        match ast {
            MathNode::Row(items) => {
                let text_count = items
                    .iter()
                    .filter(|n| matches!(n, MathNode::Text { .. }))
                    .count();
                assert_eq!(text_count, 2);
            }
            other => panic!("expected Row, got {other:?}"),
        }
    }

    #[test]
    fn parses_matrix_cases_and_sqrt_without_panicking() {
        let ast = parse_latex(
            r"f(x) = \begin{cases} \sqrt[3]{x^2 + 1}, & x \ge 0 \\ \frac{-1}{x}, & x < 0 \end{cases}",
        );
        match ast {
            MathNode::Row(items) => {
                assert!(items.iter().any(|n| matches!(
                    n,
                    MathNode::Matrix {
                        kind: MatrixKind::Cases,
                        rows
                    } if rows.len() == 2
                )));
            }
            other => panic!("expected Row with Cases, got {other:?}"),
        }
    }

    #[test]
    fn parses_sqrt_2pi_sigma_fully_inside_radicand() {
        let ast = parse_latex(r"\sqrt{2\pi}\sigma");
        match ast {
            MathNode::Row(items) => {
                assert_eq!(items.len(), 2, "got: {items:?}");
                match &items[0] {
                    MathNode::Sqrt { body, .. } => match body.as_ref() {
                        MathNode::Row(inner) => {
                            assert_eq!(inner.len(), 2, "expected 2 and pi inside sqrt: {inner:?}");
                        }
                        other => panic!("expected Row([2, pi]), got {other:?}"),
                    },
                    other => panic!("expected Sqrt, got {other:?}"),
                }
            }
            other => panic!("expected Row, got {other:?}"),
        }
    }

    #[test]
    fn parses_unbraced_single_token_frac_and_scripts() {
        assert_eq!(
            parse_latex(r"\frac12"),
            MathNode::Frac {
                num: Box::new(MathNode::Number("1".into())),
                den: Box::new(MathNode::Number("2".into())),
                style: FracStyle::Auto,
            }
        );

        assert_eq!(
            parse_latex(r"x_12"),
            MathNode::Row(vec![
                MathNode::Script {
                    base: Box::new(MathNode::Ident("x".into())),
                    sub: Some(Box::new(MathNode::Number("1".into()))),
                    sup: None,
                },
                MathNode::Number("2".into()),
            ])
        );

        // Malformed missing denominator must not swallow the enclosing `}`
        let malformed = parse_latex(r"\frac{\frac{1}}{2}");
        match malformed {
            MathNode::Frac { num, den, .. } => {
                assert_eq!(
                    *num,
                    MathNode::Frac {
                        num: Box::new(MathNode::Number("1".into())),
                        den: Box::new(MathNode::Row(Vec::new())),
                        style: FracStyle::Auto,
                    }
                );
                assert_eq!(*den, MathNode::Number("2".into()));
            }
            other => panic!("expected outer Frac, got {other:?}"),
        }
    }

    #[test]
    fn parses_aligned_with_nested_unbraced_frac12() {
        let ast = parse_latex(
            r"\begin{aligned}
p(x_1\mid0)
&=\frac{(1-P)\cdot\frac12}{(1-P)\cdot\frac12+P\cdot\frac12}=1-P,\\
p(x_2\mid0)&=P.
\end{aligned}",
        );
        match ast {
            MathNode::Matrix {
                kind: MatrixKind::Aligned,
                rows,
            } => {
                assert_eq!(rows.len(), 2, "expected 2 aligned rows, got: {rows:?}");
                assert_eq!(rows[0].len(), 2, "expected 2 cells in row 0: {:?}", rows[0]);
                assert_eq!(rows[1].len(), 2, "expected 2 cells in row 1: {:?}", rows[1]);
                // Row 0 RHS should contain an outer Frac whose numerator ends with \frac{1}{2}
                match &rows[0][1] {
                    MathNode::Row(items) => {
                        let frac = items
                            .iter()
                            .find(|n| matches!(n, MathNode::Frac { .. }))
                            .expect("expected outer Frac in row 0 RHS");
                        match frac {
                            MathNode::Frac { num, den, .. } => {
                                let has_half = |node: &MathNode| match node {
                                    MathNode::Row(ns) => ns.iter().any(|n| {
                                        matches!(
                                            n,
                                            MathNode::Frac { num, den, .. }
                                                if **num == MathNode::Number("1".into())
                                                    && **den == MathNode::Number("2".into())
                                        )
                                    }),
                                    _ => false,
                                };
                                assert!(
                                    has_half(num),
                                    "expected \\frac{{1}}{{2}} in numerator: {num:?}"
                                );
                                assert!(
                                    has_half(den),
                                    "expected \\frac{{1}}{{2}} in denominator: {den:?}"
                                );
                            }
                            _ => unreachable!(),
                        }
                    }
                    other => panic!("expected Row in row 0 RHS, got {other:?}"),
                }
            }
            other => panic!("expected Aligned matrix, got {other:?}"),
        }
    }
}
