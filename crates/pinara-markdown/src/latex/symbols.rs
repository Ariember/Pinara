//! Symbol tables and Unicode mathematical alphabet mappers for LaTeX commands.

use super::ast::OpKind;

/// Resolved LaTeX symbol entry.
#[derive(Debug, Clone, Copy)]
pub struct SymbolEntry {
    pub glyph: &'static str,
    pub kind: OpKind,
    pub italic: bool,
}

/// Big operator metadata (`\sum`, `\prod`, `\int`, ...).
#[derive(Debug, Clone, Copy)]
pub struct BigOpEntry {
    pub symbol: &'static str,
    pub is_word: bool,
    pub limits_default: bool,
}

/// Looks up a standard LaTeX big operator command (without leading `\`).
pub fn lookup_big_op(cmd: &str) -> Option<BigOpEntry> {
    let entry = match cmd {
        "sum" => BigOpEntry {
            symbol: "∑",
            is_word: false,
            limits_default: true,
        },
        "prod" => BigOpEntry {
            symbol: "∏",
            is_word: false,
            limits_default: true,
        },
        "coprod" => BigOpEntry {
            symbol: "∐",
            is_word: false,
            limits_default: true,
        },
        "int" | "smallint" => BigOpEntry {
            symbol: "∫",
            is_word: false,
            limits_default: false,
        },
        "iint" => BigOpEntry {
            symbol: "∬",
            is_word: false,
            limits_default: false,
        },
        "iiint" => BigOpEntry {
            symbol: "∭",
            is_word: false,
            limits_default: false,
        },
        "oint" => BigOpEntry {
            symbol: "∮",
            is_word: false,
            limits_default: false,
        },
        "bigcup" => BigOpEntry {
            symbol: "⋃",
            is_word: false,
            limits_default: true,
        },
        "bigcap" => BigOpEntry {
            symbol: "⋂",
            is_word: false,
            limits_default: true,
        },
        "bigvee" => BigOpEntry {
            symbol: "⋁",
            is_word: false,
            limits_default: true,
        },
        "bigwedge" => BigOpEntry {
            symbol: "⋀",
            is_word: false,
            limits_default: true,
        },
        "bigoplus" => BigOpEntry {
            symbol: "⨁",
            is_word: false,
            limits_default: true,
        },
        "bigotimes" => BigOpEntry {
            symbol: "⨂",
            is_word: false,
            limits_default: true,
        },
        "bigsqcup" => BigOpEntry {
            symbol: "⨆",
            is_word: false,
            limits_default: true,
        },
        "biguplus" => BigOpEntry {
            symbol: "⨄",
            is_word: false,
            limits_default: true,
        },
        // Word-form limit operators (place sub/sup below in display mode)
        "lim" => BigOpEntry {
            symbol: "lim",
            is_word: true,
            limits_default: true,
        },
        "limsup" => BigOpEntry {
            symbol: "lim sup",
            is_word: true,
            limits_default: true,
        },
        "liminf" => BigOpEntry {
            symbol: "lim inf",
            is_word: true,
            limits_default: true,
        },
        "max" => BigOpEntry {
            symbol: "max",
            is_word: true,
            limits_default: true,
        },
        "min" => BigOpEntry {
            symbol: "min",
            is_word: true,
            limits_default: true,
        },
        "sup" => BigOpEntry {
            symbol: "sup",
            is_word: true,
            limits_default: true,
        },
        "inf" => BigOpEntry {
            symbol: "inf",
            is_word: true,
            limits_default: true,
        },
        "argmax" => BigOpEntry {
            symbol: "arg max",
            is_word: true,
            limits_default: true,
        },
        "argmin" => BigOpEntry {
            symbol: "arg min",
            is_word: true,
            limits_default: true,
        },
        "det" => BigOpEntry {
            symbol: "det",
            is_word: true,
            limits_default: true,
        },
        "Pr" => BigOpEntry {
            symbol: "Pr",
            is_word: true,
            limits_default: true,
        },
        _ => return None,
    };
    Some(entry)
}

/// Looks up standard upright mathematical function names (`\sin`, `\log`, `\exp`, ...).
pub fn lookup_operator_name(cmd: &str) -> Option<&'static str> {
    match cmd {
        "sin" => Some("sin"),
        "cos" => Some("cos"),
        "tan" => Some("tan"),
        "cot" => Some("cot"),
        "sec" => Some("sec"),
        "csc" => Some("csc"),
        "arcsin" => Some("arcsin"),
        "arccos" => Some("arccos"),
        "arctan" => Some("arctan"),
        "sinh" => Some("sinh"),
        "cosh" => Some("cosh"),
        "tanh" => Some("tanh"),
        "coth" => Some("coth"),
        "log" => Some("log"),
        "ln" => Some("ln"),
        "lg" => Some("lg"),
        "exp" => Some("exp"),
        "arg" => Some("arg"),
        "deg" => Some("deg"),
        "dim" => Some("dim"),
        "gcd" => Some("gcd"),
        "hom" => Some("hom"),
        "ker" => Some("ker"),
        "mod" | "bmod" => Some("mod"),
        "Var" => Some("Var"),
        "Cov" => Some("Cov"),
        "Tr" | "tr" => Some("tr"),
        "rank" => Some("rank"),
        "diag" => Some("diag"),
        "sgn" | "sign" => Some("sgn"),
        _ => None,
    }
}

/// Looks up Greek letters, relations, binary ops, arrows, and special symbols.
pub fn lookup_symbol(cmd: &str) -> Option<SymbolEntry> {
    let ord = |glyph| SymbolEntry {
        glyph,
        kind: OpKind::Ordinary,
        italic: false,
    };
    let ord_it = |glyph| SymbolEntry {
        glyph,
        kind: OpKind::Ordinary,
        italic: true,
    };
    let bin = |glyph| SymbolEntry {
        glyph,
        kind: OpKind::Binary,
        italic: false,
    };
    let rel = |glyph| SymbolEntry {
        glyph,
        kind: OpKind::Relation,
        italic: false,
    };

    let entry = match cmd {
        // Lowercase Greek (italic in TeX)
        "alpha" => ord_it("α"),
        "beta" => ord_it("β"),
        "gamma" => ord_it("γ"),
        "delta" => ord_it("δ"),
        "epsilon" => ord_it("ϵ"),
        "varepsilon" => ord_it("ε"),
        "zeta" => ord_it("ζ"),
        "eta" => ord_it("η"),
        "theta" => ord_it("θ"),
        "vartheta" => ord_it("ϑ"),
        "iota" => ord_it("ι"),
        "kappa" => ord_it("κ"),
        "lambda" => ord_it("λ"),
        "mu" => ord_it("μ"),
        "nu" => ord_it("ν"),
        "xi" => ord_it("ξ"),
        "pi" => ord_it("π"),
        "varpi" => ord_it("ϖ"),
        "rho" => ord_it("ρ"),
        "varrho" => ord_it("ϱ"),
        "sigma" => ord_it("σ"),
        "varsigma" => ord_it("ς"),
        "tau" => ord_it("τ"),
        "upsilon" => ord_it("υ"),
        "phi" => ord_it("ϕ"),
        "varphi" => ord_it("φ"),
        "chi" => ord_it("χ"),
        "psi" => ord_it("ψ"),
        "omega" => ord_it("ω"),

        // Uppercase Greek (upright in TeX)
        "Gamma" => ord("Γ"),
        "Delta" => ord("Δ"),
        "Theta" => ord("Θ"),
        "Lambda" => ord("Λ"),
        "Xi" => ord("Ξ"),
        "Pi" => ord("Π"),
        "Sigma" => ord("Σ"),
        "Upsilon" => ord("Υ"),
        "Phi" => ord("Φ"),
        "Psi" => ord("Ψ"),
        "Omega" => ord("Ω"),

        // Binary operators
        "pm" => bin("±"),
        "mp" => bin("∓"),
        "times" => bin("×"),
        "div" => bin("÷"),
        "cdot" | "cdotp" => bin("·"),
        "ast" => bin("∗"),
        "star" => bin("⋆"),
        "circ" => bin("∘"),
        "bullet" => bin("•"),
        "oplus" => bin("⊕"),
        "ominus" => bin("⊖"),
        "otimes" => bin("⊗"),
        "oslash" => bin("⊘"),
        "odot" => bin("⊙"),
        "cap" => bin("∩"),
        "cup" => bin("∪"),
        "uplus" => bin("⊎"),
        "sqcap" => bin("⊓"),
        "sqcup" => bin("⊔"),
        "wedge" | "land" => bin("∧"),
        "vee" | "lor" => bin("∨"),
        "setminus" | "smallsetminus" => bin("∖"),
        "wr" => bin("≀"),
        "diamond" => bin("⋄"),
        "triangle" | "bigtriangleup" => bin("△"),
        "bigtriangledown" => bin("▽"),
        "dagger" => bin("†"),
        "ddagger" => bin("‡"),

        // Relations
        "le" | "leq" | "leqslant" => rel("≤"),
        "ge" | "geq" | "geqslant" => rel("≥"),
        "ne" | "neq" => rel("≠"),
        "approx" => rel("≈"),
        "equiv" => rel("≡"),
        "sim" => rel("∼"),
        "simeq" => rel("≃"),
        "cong" => rel("≅"),
        "propto" => rel("∝"),
        "ll" => rel("≪"),
        "gg" => rel("≫"),
        "prec" => rel("≺"),
        "succ" => rel("≻"),
        "preceq" => rel("⪯"),
        "succeq" => rel("⪰"),
        "in" => rel("∈"),
        "notin" => rel("∉"),
        "ni" | "owns" => rel("∋"),
        "subset" => rel("⊂"),
        "subseteq" => rel("⊆"),
        "supset" => rel("⊃"),
        "supseteq" => rel("⊇"),
        "subsetneq" => rel("⊊"),
        "supsetneq" => rel("⊋"),
        "sqsubset" => rel("⊏"),
        "sqsubseteq" => rel("⊑"),
        "sqsupset" => rel("⊐"),
        "sqsupseteq" => rel("⊒"),
        "mid" | "vert" => rel("|"),
        "nmid" => rel("∤"),
        "parallel" | "Vert" => rel("∥"),
        "perp" | "bot" => rel("⊥"),
        "top" => ord("⊤"),
        "vdash" => rel("⊢"),
        "dashv" => rel("⊣"),
        "models" => rel("⊨"),
        "bowtie" => rel("⋈"),
        "asymp" => rel("≍"),
        "doteq" => rel("≐"),
        "triangleq" => rel("≜"),
        "coloneqq" => rel("≔"),
        "eqqcolon" => rel("≕"),

        // Arrows
        "to" | "rightarrow" => rel("→"),
        "gets" | "leftarrow" => rel("←"),
        "leftrightarrow" => rel("↔"),
        "Rightarrow" | "implies" => rel("⇒"),
        "Leftarrow" | "impliedby" => rel("⇐"),
        "Leftrightarrow" | "iff" => rel("⇔"),
        "longrightarrow" => rel("⟶"),
        "longleftarrow" => rel("⟵"),
        "longleftrightarrow" => rel("⟷"),
        "Longrightarrow" => rel("⟹"),
        "Longleftarrow" => rel("⟸"),
        "Longleftrightarrow" => rel("⟺"),
        "mapsto" => rel("↦"),
        "longmapsto" => rel("⟼"),
        "hookrightarrow" => rel("↪"),
        "hookleftarrow" => rel("↩"),
        "uparrow" => rel("↑"),
        "downarrow" => rel("↓"),
        "updownarrow" => rel("↕"),
        "Uparrow" => rel("⇑"),
        "Downarrow" => rel("⇓"),
        "nearrow" => rel("↗"),
        "searrow" => rel("↘"),
        "swarrow" => rel("↙"),
        "nwarrow" => rel("↖"),
        "rightharpoonup" => rel("⇀"),
        "rightharpoondown" => rel("⇁"),
        "rightleftharpoons" => rel("⇌"),

        // Logic, sets, calculus, dots & misc
        "forall" => SymbolEntry {
            glyph: "∀",
            kind: OpKind::Prefix,
            italic: false,
        },
        "exists" => SymbolEntry {
            glyph: "∃",
            kind: OpKind::Prefix,
            italic: false,
        },
        "nexists" => SymbolEntry {
            glyph: "∄",
            kind: OpKind::Prefix,
            italic: false,
        },
        "neg" | "lnot" => SymbolEntry {
            glyph: "¬",
            kind: OpKind::Prefix,
            italic: false,
        },
        "emptyset" | "varnothing" => ord("∅"),
        "infty" => ord("∞"),
        "partial" => ord("∂"),
        "nabla" => ord("∇"),
        "aleph" => ord("ℵ"),
        "hbar" => ord("ℏ"),
        "ell" => ord("ℓ"),
        "wp" => ord("℘"),
        "Re" => ord("ℜ"),
        "Im" => ord("ℑ"),
        "imath" => ord_it("ı"),
        "jmath" => ord_it("ȷ"),
        "angle" => ord("∠"),
        "measuredangle" => ord("∡"),
        "degree" => ord("°"),
        "prime" => ord("′"),
        "backprime" => ord("‵"),
        "dots" | "ldots" => ord("…"),
        "cdots" => ord("⋯"),
        "vdots" => ord("⋮"),
        "ddots" => ord("⋱"),
        "therefore" => rel("∴"),
        "because" => rel("∵"),
        "checkmark" => ord("✓"),
        "square" | "Box" | "qed" => ord("□"),
        "blacksquare" => ord("■"),
        "sharp" => ord("♯"),
        "flat" => ord("♭"),
        "natural" => ord("♮"),
        "clubsuit" => ord("♣"),
        "diamondsuit" => ord("♢"),
        "heartsuit" => ord("♡"),
        "spadesuit" => ord("♠"),

        // Delimiter commands used standalone
        "{" | "lbrace" => SymbolEntry {
            glyph: "{",
            kind: OpKind::Open,
            italic: false,
        },
        "}" | "rbrace" => SymbolEntry {
            glyph: "}",
            kind: OpKind::Close,
            italic: false,
        },
        "langle" => SymbolEntry {
            glyph: "⟨",
            kind: OpKind::Open,
            italic: false,
        },
        "rangle" => SymbolEntry {
            glyph: "⟩",
            kind: OpKind::Close,
            italic: false,
        },
        "lfloor" => SymbolEntry {
            glyph: "⌊",
            kind: OpKind::Open,
            italic: false,
        },
        "rfloor" => SymbolEntry {
            glyph: "⌋",
            kind: OpKind::Close,
            italic: false,
        },
        "lceil" => SymbolEntry {
            glyph: "⌈",
            kind: OpKind::Open,
            italic: false,
        },
        "rceil" => SymbolEntry {
            glyph: "⌉",
            kind: OpKind::Close,
            italic: false,
        },
        "backslash" => ord("\\"),

        // Escaped punctuation
        "%" => ord("%"),
        "_" => ord("_"),
        "&" => ord("&"),
        "#" => ord("#"),
        "$" => ord("$"),

        _ => return None,
    };
    Some(entry)
}

/// Maps ASCII uppercase/digits to Unicode Blackboard Bold (`\mathbb{R}` -> `ℝ`).
pub fn to_blackboard_bold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'C' => 'ℂ',
            'H' => 'ℍ',
            'N' => 'ℕ',
            'P' => 'ℙ',
            'Q' => 'ℚ',
            'R' => 'ℝ',
            'Z' => 'ℤ',
            'A'..='Z' => {
                // Unicode Mathematical Double-Struck Capital Letters start at U+1D538
                char::from_u32(0x1D538 + (c as u32 - 'A' as u32)).unwrap_or(c)
            }
            'a'..='z' => char::from_u32(0x1D552 + (c as u32 - 'a' as u32)).unwrap_or(c),
            '0'..='9' => char::from_u32(0x1D7D8 + (c as u32 - '0' as u32)).unwrap_or(c),
            other => other,
        })
        .collect()
}

/// Maps ASCII uppercase letters to Unicode Mathematical Script (`\mathcal{F}` -> `ℱ`).
pub fn to_calligraphic(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'B' => 'ℬ',
            'E' => 'ℰ',
            'F' => 'ℱ',
            'H' => 'ℋ',
            'I' => 'ℐ',
            'L' => 'ℒ',
            'M' => 'ℳ',
            'R' => 'ℛ',
            'A'..='Z' => char::from_u32(0x1D49C + (c as u32 - 'A' as u32)).unwrap_or(c),
            other => other,
        })
        .collect()
}
