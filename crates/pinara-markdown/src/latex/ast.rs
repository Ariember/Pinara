//! AST definitions for the native GPUI LaTeX math engine.

/// TeX mathematical operator spacing class (per *The TeXbook* Chapter 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// Ordinary symbol (variables, constants, Greek letters): no extra spacing.
    Ordinary,
    /// Binary operator (`+`, `-`, `\times`, `\cdot`, `\cap`, `\cup`): medium space (4/18 em).
    Binary,
    /// Relation (`=`, `<`, `>`, `\le`, `\ge`, `\in`, `\mid`, `\to`): thick space (5/18 em).
    Relation,
    /// Punctuation (`,`, `;`): thin trailing space (3/18 em).
    Punctuation,
    /// Opening delimiter (`(`, `[`, `\{`, `\langle`).
    Open,
    /// Closing delimiter (`)`, `]`, `\}`, `\rangle`).
    Close,
    /// Prefix/unary operator (e.g. unary `-`, `\neg`, `\forall`, `\exists`).
    Prefix,
}

/// Stretchy delimiter kinds for `\left ... \right` and matrix environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delimiter {
    None,
    ParenLeft,
    ParenRight,
    BracketLeft,
    BracketRight,
    BraceLeft,
    BraceRight,
    Pipe,
    DoublePipe,
    AngleLeft,
    AngleRight,
    FloorLeft,
    FloorRight,
    CeilLeft,
    CeilRight,
    Slash,
    Backslash,
}

impl Delimiter {
    pub(super) fn glyph(self) -> &'static str {
        match self {
            Self::None => "",
            Self::ParenLeft => "(",
            Self::ParenRight => ")",
            Self::BracketLeft => "[",
            Self::BracketRight => "]",
            Self::BraceLeft => "{",
            Self::BraceRight => "}",
            Self::Pipe => "|",
            Self::DoublePipe => "‖",
            Self::AngleLeft => "⟨",
            Self::AngleRight => "⟩",
            Self::FloorLeft => "⌊",
            Self::FloorRight => "⌋",
            Self::CeilLeft => "⌈",
            Self::CeilRight => "⌉",
            Self::Slash => "/",
            Self::Backslash => "\\",
        }
    }
}

/// Fraction rendering style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FracStyle {
    /// Standard `\frac` (inherits current math style).
    Auto,
    /// Forced display style (`\dfrac`).
    Display,
    /// Forced text style (`\tfrac`).
    Text,
    /// Binomial (`\binom`): no vinculum rule, wrapped in tall parentheses.
    Binom,
}

/// Mathematical accents / over- and under-decorations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentKind {
    Hat,
    WideHat,
    Tilde,
    WideTilde,
    Bar,
    Overline,
    Underline,
    Vec,
    Dot,
    DDot,
}

/// Supported LaTeX matrix & multi-line alignment environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixKind {
    Plain,
    Paren,      // pmatrix
    Bracket,    // bmatrix
    Brace,      // Bmatrix
    Pipe,       // vmatrix
    DoublePipe, // Vmatrix
    Cases,      // cases
    Aligned,    // aligned / align / align*
    Gathered,   // gathered / gather / gather*
}

/// Font variant overrides inside math mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathFontVariant {
    Normal,
    Roman,        // \mathrm
    Italic,       // \mathit
    Bold,         // \mathbf / \boldsymbol / \bm
    Blackboard,   // \mathbb
    Calligraphic, // \mathcal
    Sans,         // \mathsf
    Monospace,    // \mathtt
}

/// Explicit limits placement override for big operators (`\sum`, `\lim`, `\int`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitsMode {
    /// Automatic (above/below in display mode if operator defaults to limits, side otherwise).
    Auto,
    /// Forced above/below (`\limits`).
    AboveBelow,
    /// Forced side sub/superscript (`\nolimits`).
    Side,
}

/// Explicit TeX math style override (`\displaystyle`, `\textstyle`, `\scriptstyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleOverride {
    Display,
    Text,
    Script,
    ScriptScript,
}

/// Parsed LaTeX mathematical expression tree.
#[derive(Debug, Clone, PartialEq)]
pub enum MathNode {
    Row(Vec<MathNode>),
    /// Italicized mathematical variable/identifier (`x`, `p`, `q`, `P`, `\alpha`).
    Ident(String),
    /// Upright numeric literal (`0`, `000`, `111`, `3.14`).
    Number(String),
    /// Upright text or named function operator (`\text{接收正确}`, `\sin`, `\log`, bare CJK).
    Text {
        content: String,
        is_operator_name: bool,
    },
    /// Mathematical symbol or operator with explicit TeX spacing class.
    Symbol {
        text: String,
        kind: OpKind,
        italic: bool,
    },
    /// Big operator (`\sum`, `\prod`, `\int`, `\bigcup`, `\lim`, `\max`, ...).
    BigOp {
        symbol: String,
        is_word: bool,
        limits_default: bool,
        limits_override: LimitsMode,
    },
    /// Subscript / superscript attached to a base node.
    Script {
        base: Box<MathNode>,
        sub: Option<Box<MathNode>>,
        sup: Option<Box<MathNode>>,
    },
    /// Fraction or binomial coefficient.
    Frac {
        num: Box<MathNode>,
        den: Box<MathNode>,
        style: FracStyle,
    },
    /// Square or n-th root (`\sqrt{x}`, `\sqrt[n]{x}`).
    Sqrt {
        index: Option<Box<MathNode>>,
        body: Box<MathNode>,
    },
    /// Stretchy `\left ... \right` group.
    Delimited {
        left: Delimiter,
        right: Delimiter,
        body: Box<MathNode>,
    },
    /// Framed formula (`\boxed{...}`).
    Boxed(Box<MathNode>),
    /// Stacked over/under annotation (`\overset{top}{base}`, `\underset{bot}{base}`).
    OverUnder {
        base: Box<MathNode>,
        over: Option<Box<MathNode>>,
        under: Option<Box<MathNode>>,
    },
    /// Accent or bar (`\hat`, `\bar`, `\overline`, `\underline`, `\vec`, `\tilde`, ...).
    Accent {
        kind: AccentKind,
        body: Box<MathNode>,
    },
    /// Explicit horizontal space in `em` units (can be negative for `\!`).
    Space(f32),
    /// Matrix, cases, aligned, or gathered 2D structure.
    Matrix {
        kind: MatrixKind,
        rows: Vec<Vec<MathNode>>,
    },
    /// Font style override (`\mathbf{...}`, `\mathbb{R}`, `\mathrm{d}`, ...).
    Styled {
        variant: MathFontVariant,
        body: Box<MathNode>,
    },
    /// Inline math-style switch (`\displaystyle`, `\textstyle`, ...).
    StyleSwitch(StyleOverride),
    /// Unrecognized command preserved gracefully without panicking.
    UnknownCommand(String),
}
