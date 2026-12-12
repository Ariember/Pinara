//! Pure-Rust AST types for Mermaid diagrams supported by `pinara-markdown`.

use std::fmt;

/// Maximum nodes/edges/items accepted from a single Mermaid block to keep rendering bounded.
pub const MAX_MERMAID_NODES: usize = 400;
pub const MAX_MERMAID_EDGES: usize = 1200;
pub const MAX_MERMAID_SEQUENCE_ITEMS: usize = 250;
pub const MAX_MERMAID_PIE_SLICES: usize = 48;
pub const MAX_MERMAID_GANTT_TASKS: usize = 150;

/// Supported Mermaid diagram families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MermaidDiagramKind {
    Flowchart,
    Sequence,
    State,
    Class,
    Er,
    Pie,
    Mindmap,
    Gantt,
}

impl MermaidDiagramKind {
    /// Concise localized display label shown in the Mermaid card header badge.
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Flowchart => pinara_core::tr!("editor.markdown.mermaid_kind_flowchart"),
            Self::Sequence => pinara_core::tr!("editor.markdown.mermaid_kind_sequence"),
            Self::State => pinara_core::tr!("editor.markdown.mermaid_kind_state"),
            Self::Class => pinara_core::tr!("editor.markdown.mermaid_kind_class"),
            Self::Er => pinara_core::tr!("editor.markdown.mermaid_kind_er"),
            Self::Pie => pinara_core::tr!("editor.markdown.mermaid_kind_pie"),
            Self::Mindmap => pinara_core::tr!("editor.markdown.mermaid_kind_mindmap"),
            Self::Gantt => pinara_core::tr!("editor.markdown.mermaid_kind_gantt"),
        }
    }
}

/// Parse or validation error returned by [`crate::mermaid::parse_mermaid`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MermaidParseError {
    Empty,
    UnsupportedDiagram { diagram_type: String },
    Syntax { line: usize, message: String },
    TooLarge { message: String },
}

impl fmt::Display for MermaidParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str(pinara_core::tr!("editor.markdown.mermaid_err_empty")),
            Self::UnsupportedDiagram { diagram_type } => f.write_str(&pinara_core::tr!(
                "editor.markdown.mermaid_err_unsupported",
                diagram_type = diagram_type
            )),
            Self::Syntax { line, message } => f.write_str(&pinara_core::tr!(
                "editor.markdown.mermaid_err_syntax",
                line = line,
                message = message
            )),
            Self::TooLarge { message } => f.write_str(&pinara_core::tr!(
                "editor.markdown.mermaid_err_too_large",
                message = message
            )),
        }
    }
}

impl std::error::Error for MermaidParseError {}

/// Top-level parsed Mermaid diagram AST.
#[derive(Debug, Clone)]
pub enum MermaidDiagram {
    Flowchart(FlowchartDiagram),
    Sequence(SequenceDiagram),
    State(StateDiagram),
    Class(ClassDiagram),
    Er(ErDiagram),
    Pie(PieDiagram),
    Mindmap(MindmapDiagram),
    Gantt(GanttDiagram),
}

impl MermaidDiagram {
    pub fn kind(&self) -> MermaidDiagramKind {
        match self {
            Self::Flowchart(_) => MermaidDiagramKind::Flowchart,
            Self::Sequence(_) => MermaidDiagramKind::Sequence,
            Self::State(_) => MermaidDiagramKind::State,
            Self::Class(_) => MermaidDiagramKind::Class,
            Self::Er(_) => MermaidDiagramKind::Er,
            Self::Pie(_) => MermaidDiagramKind::Pie,
            Self::Mindmap(_) => MermaidDiagramKind::Mindmap,
            Self::Gantt(_) => MermaidDiagramKind::Gantt,
        }
    }

    pub fn title(&self) -> Option<&str> {
        match self {
            Self::Flowchart(d) => d.title.as_deref(),
            Self::Sequence(d) => d.title.as_deref(),
            Self::State(d) => d.title.as_deref(),
            Self::Class(d) => d.title.as_deref(),
            Self::Er(d) => d.title.as_deref(),
            Self::Pie(d) => d.title.as_deref(),
            Self::Mindmap(d) => d.title.as_deref(),
            Self::Gantt(d) => d.title.as_deref(),
        }
    }
}

// ============================================================================
// 1. Flowchart / Graph
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlowDirection {
    #[default]
    TB,
    BT,
    LR,
    RL,
}

impl FlowDirection {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "TB" | "TD" => Some(Self::TB),
            "BT" => Some(Self::BT),
            "LR" => Some(Self::LR),
            "RL" => Some(Self::RL),
            _ => None,
        }
    }

    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::LR | Self::RL)
    }

    pub fn is_reversed(self) -> bool {
        matches!(self, Self::RL | Self::BT)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeShape {
    #[default]
    Rect,
    Rounded,
    Stadium,
    Subroutine,
    Cylinder,
    Circle,
    DoubleCircle,
    Diamond,
    Hexagon,
    Asymmetric,
    Parallelogram,
    ParallelogramAlt,
    Trapezoid,
    TrapezoidAlt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EdgeLineStyle {
    #[default]
    Solid,
    Dotted,
    Thick,
    Invisible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArrowEnd {
    #[default]
    None,
    Arrow,
    OpenArrow,
    Circle,
    Cross,
    FilledDiamond,
    HollowDiamond,
    HollowTriangle,
    CrowOne,
    CrowZeroOrOne,
    CrowMany,
    CrowOneOrMore,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeStyleOverride {
    pub fill: Option<u32>,
    pub stroke: Option<u32>,
    pub text_color: Option<u32>,
    pub stroke_width: Option<f32>,
}

impl NodeStyleOverride {
    pub fn merge_from(&mut self, other: &Self) {
        if other.fill.is_some() {
            self.fill = other.fill;
        }
        if other.stroke.is_some() {
            self.stroke = other.stroke;
        }
        if other.text_color.is_some() {
            self.text_color = other.text_color;
        }
        if other.stroke_width.is_some() {
            self.stroke_width = other.stroke_width;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fill.is_none()
            && self.stroke.is_none()
            && self.text_color.is_none()
            && self.stroke_width.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct FlowNode {
    pub id: String,
    pub label: String,
    pub shape: NodeShape,
    pub subgraph: Option<usize>,
    pub style: NodeStyleOverride,
}

#[derive(Debug, Clone)]
pub struct FlowEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub line_style: EdgeLineStyle,
    pub start_arrow: ArrowEnd,
    pub end_arrow: ArrowEnd,
}

#[derive(Debug, Clone)]
pub struct FlowSubgraph {
    pub id: String,
    pub title: String,
    pub parent: Option<usize>,
    pub direction: Option<FlowDirection>,
    pub style: NodeStyleOverride,
}

#[derive(Debug, Clone, Default)]
pub struct FlowchartDiagram {
    pub title: Option<String>,
    pub direction: FlowDirection,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    pub subgraphs: Vec<FlowSubgraph>,
}

// ============================================================================
// 2. Sequence Diagram
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParticipantKind {
    Participant,
    Actor,
}

#[derive(Debug, Clone)]
pub struct SeqParticipant {
    pub id: String,
    pub label: String,
    pub kind: ParticipantKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqArrowKind {
    SolidArrow,      // ->>
    DottedArrow,     // -->>
    SolidLine,       // ->
    DottedLine,      // -->
    SolidOpenArrow,  // -)
    DottedOpenArrow, // --)
    SolidCross,      // -x
    DottedCross,     // --x
}

impl SeqArrowKind {
    pub fn is_dotted(self) -> bool {
        matches!(
            self,
            Self::DottedArrow | Self::DottedLine | Self::DottedOpenArrow | Self::DottedCross
        )
    }

    pub fn end_marker(self) -> ArrowEnd {
        match self {
            Self::SolidArrow | Self::DottedArrow => ArrowEnd::Arrow,
            Self::SolidLine | Self::DottedLine => ArrowEnd::None,
            Self::SolidOpenArrow | Self::DottedOpenArrow => ArrowEnd::OpenArrow,
            Self::SolidCross | Self::DottedCross => ArrowEnd::Cross,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqNotePosition {
    LeftOf,
    RightOf,
    Over,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqBlockKind {
    Loop,
    Alt,
    Opt,
    Par,
    Critical,
    Break,
    Rect,
}

impl SeqBlockKind {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Loop => "loop",
            Self::Alt => "alt",
            Self::Opt => "opt",
            Self::Par => "par",
            Self::Critical => "critical",
            Self::Break => "break",
            Self::Rect => "rect",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SeqBlockSection {
    pub label: String,
    pub items: Vec<SeqItem>,
}

#[derive(Debug, Clone)]
pub enum SeqItem {
    Message {
        from: usize,
        to: usize,
        arrow: SeqArrowKind,
        label: String,
        activate_target: bool,
        deactivate_source: bool,
    },
    Activate(usize),
    Deactivate(usize),
    Note {
        position: SeqNotePosition,
        participants: Vec<usize>,
        text: String,
    },
    Block {
        kind: SeqBlockKind,
        tint_rgb: Option<u32>,
        sections: Vec<SeqBlockSection>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SequenceDiagram {
    pub title: Option<String>,
    pub autonumber: bool,
    pub participants: Vec<SeqParticipant>,
    pub items: Vec<SeqItem>,
}

// ============================================================================
// 3. State Diagram
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateNodeKind {
    Normal,
    Start,
    End,
    ForkJoin,
    Choice,
}

#[derive(Debug, Clone)]
pub struct StateNode {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: StateNodeKind,
    pub parent: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct StateComposite {
    pub id: String,
    pub title: String,
    pub parent: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct StateDiagram {
    pub title: Option<String>,
    pub direction: FlowDirection,
    pub states: Vec<StateNode>,
    pub composites: Vec<StateComposite>,
    pub transitions: Vec<StateTransition>,
}

// ============================================================================
// 4. Class Diagram
// ============================================================================

#[derive(Debug, Clone)]
pub struct ClassEntity {
    pub id: String,
    pub label: String,
    pub annotation: Option<String>,
    pub fields: Vec<String>,
    pub methods: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ClassRelation {
    pub from: String,
    pub to: String,
    pub line_style: EdgeLineStyle,
    pub start_arrow: ArrowEnd,
    pub end_arrow: ArrowEnd,
    pub from_card: Option<String>,
    pub to_card: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ClassDiagram {
    pub title: Option<String>,
    pub direction: FlowDirection,
    pub classes: Vec<ClassEntity>,
    pub relations: Vec<ClassRelation>,
}

// ============================================================================
// 5. Entity-Relationship Diagram (ER)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ErAttribute {
    pub attr_type: String,
    pub name: String,
    pub keys: String,
    pub comment: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ErEntity {
    pub id: String,
    pub label: String,
    pub attributes: Vec<ErAttribute>,
}

#[derive(Debug, Clone)]
pub struct ErRelation {
    pub from: String,
    pub to: String,
    pub start_card: ArrowEnd,
    pub end_card: ArrowEnd,
    pub identifying: bool,
    pub label: String,
}

#[derive(Debug, Clone, Default)]
pub struct ErDiagram {
    pub title: Option<String>,
    pub direction: FlowDirection,
    pub entities: Vec<ErEntity>,
    pub relations: Vec<ErRelation>,
}

// ============================================================================
// 6. Pie Chart
// ============================================================================

#[derive(Debug, Clone)]
pub struct PieSlice {
    pub label: String,
    pub value: f64,
}

#[derive(Debug, Clone, Default)]
pub struct PieDiagram {
    pub title: Option<String>,
    pub show_data: bool,
    pub slices: Vec<PieSlice>,
}

// ============================================================================
// 7. Mindmap
// ============================================================================

#[derive(Debug, Clone)]
pub struct MindmapNode {
    pub label: String,
    pub shape: NodeShape,
    pub children: Vec<MindmapNode>,
}

#[derive(Debug, Clone)]
pub struct MindmapDiagram {
    pub title: Option<String>,
    pub root: MindmapNode,
}

// ============================================================================
// 8. Gantt Chart
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GanttTaskStatus {
    #[default]
    Normal,
    Done,
    Active,
    Critical,
    Milestone,
}

#[derive(Debug, Clone)]
pub struct GanttTask {
    pub id: Option<String>,
    pub label: String,
    pub section: String,
    pub status: GanttTaskStatus,
    /// Relative start day offset from chart day 0.
    pub start_day: f32,
    /// Duration in days (0.0 for milestones).
    pub duration_days: f32,
}

#[derive(Debug, Clone, Default)]
pub struct GanttDiagram {
    pub title: Option<String>,
    pub start_epoch_days: Option<i64>,
    pub sections: Vec<String>,
    pub tasks: Vec<GanttTask>,
}
