//! Pure-Rust native GPUI Mermaid diagram engine (zero WebView, zero external JS runtime).
//!
//! Supports Flowchart/Graph, Sequence, State, Class, ER, Pie, Mindmap, and Gantt diagrams,
//! with per-block `图表 | 源码` view toggling, zoom controls, syntax-highlighted source mode,
//! and honest syntax/unsupported-diagram fallback.

pub mod ast;
pub mod canvas;
pub mod layered;
pub mod layout;
pub mod parser;
pub mod view;

pub use ast::{
    ArrowEnd, ClassDiagram, EdgeLineStyle, ErDiagram, FlowDirection, FlowchartDiagram,
    GanttDiagram, MermaidDiagram, MermaidDiagramKind, MermaidParseError, MindmapDiagram, NodeShape,
    PieDiagram, SequenceDiagram, StateDiagram,
};
pub use canvas::{CanvasOp, DrawCmd, MermaidCanvas, paint_mermaid_canvas};
pub use layout::{layout_mermaid, layout_mermaid_with};
pub use parser::parse_mermaid;
pub use view::{MermaidBlockView, MermaidDiagramView, MermaidDisplayMode};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chained_flowchart_lr_from_demo_vault() {
        let src = "flowchart LR\n  Editor --> Daemon --> IndexSQLite\n";
        let diag = parse_mermaid(src).expect("should parse chained flowchart");
        let MermaidDiagram::Flowchart(fc) = diag else {
            panic!("expected flowchart");
        };
        assert_eq!(fc.direction, FlowDirection::LR);
        assert_eq!(fc.nodes.len(), 3);
        assert_eq!(fc.edges.len(), 2);
        assert_eq!(fc.edges[0].from, "Editor");
        assert_eq!(fc.edges[0].to, "Daemon");
        assert_eq!(fc.edges[1].from, "Daemon");
        assert_eq!(fc.edges[1].to, "IndexSQLite");
    }

    #[test]
    fn parses_architecture_flowchart_with_quoted_cjk_labels() {
        let src = r#"
flowchart TB
  GUI["weftleaf.exe (GPUI Kit 桌面端 + 原生只读预览)"] --> IPC["weftleaf-protocol (Windows Named Pipe IPC)"]
  CLI["weftleaf-cli.exe (命令行客户端，零 GPUI/SQLite 依赖)"] --> IPC
  IPC --> DAEMON["weftleafd.exe (单实例后台服务)"]
  DAEMON --> STORAGE[("weftleaf-storage")]
"#;
        let MermaidDiagram::Flowchart(fc) = parse_mermaid(src).expect("should parse") else {
            panic!("expected flowchart");
        };
        assert_eq!(fc.direction, FlowDirection::TB);
        assert_eq!(fc.nodes.len(), 5);
        assert_eq!(
            fc.nodes[0].label,
            "weftleaf.exe (GPUI Kit 桌面端 + 原生只读预览)"
        );
        assert_eq!(fc.nodes[4].shape, NodeShape::Cylinder);
        assert_eq!(fc.edges.len(), 4);
    }

    #[test]
    fn parses_flowchart_shapes_subgraphs_styles_and_edge_labels() {
        let src = r#"
%% comment line
flowchart TD
  subgraph core [核心引擎]
    A([开始]) --> B{是否有效?}
    B -->|是| C[(SQLite 索引)]:::db
    B -- 否 --> D[返回错误]
  end
  C -.-> E((完成))
  classDef db fill:#eefbf8,stroke:#0f9488,color:#134e4a
"#;
        let MermaidDiagram::Flowchart(fc) = parse_mermaid(src).expect("should parse") else {
            panic!("expected flowchart");
        };
        assert_eq!(fc.subgraphs.len(), 1);
        assert_eq!(fc.subgraphs[0].title, "核心引擎");
        assert_eq!(fc.nodes.len(), 5);
        assert_eq!(fc.nodes[0].shape, NodeShape::Stadium);
        assert_eq!(fc.nodes[1].shape, NodeShape::Diamond);
        assert_eq!(fc.nodes[2].shape, NodeShape::Cylinder);
        assert_eq!(fc.nodes[2].style.fill, Some(0xEEFBF8));
        assert_eq!(fc.nodes[4].shape, NodeShape::Circle);
        assert_eq!(fc.edges[1].label.as_deref(), Some("是"));
        assert_eq!(fc.edges[2].label.as_deref(), Some("否"));
        assert_eq!(fc.edges[3].line_style, EdgeLineStyle::Dotted);
    }

    #[test]
    fn parses_sequence_diagram_with_actors_alt_and_notes() {
        let src = r#"
sequenceDiagram
  autonumber
  actor U as 用户
  participant GUI as 桌面端
  participant D as weftleafd
  U->>GUI: 按下 Ctrl+S
  GUI->>+D: save_document(expected_rev)
  alt 修订号一致
    D-->>GUI: Saved(new_rev)
  else 外部已修改
    D-->>-GUI: Conflict(recovery_ref)
  end
  Note right of GUI: 保留未保存草稿
"#;
        let MermaidDiagram::Sequence(seq) = parse_mermaid(src).expect("should parse") else {
            panic!("expected sequence");
        };
        assert!(seq.autonumber);
        assert_eq!(seq.participants.len(), 3);
        assert_eq!(seq.participants[0].label, "用户");
        assert_eq!(seq.items.len(), 4);
    }

    #[test]
    fn parses_state_class_er_pie_mindmap_and_gantt() {
        let st = parse_mermaid(
            "stateDiagram-v2\n  [*] --> Editing\n  Editing --> Saved : Ctrl+S\n  Saved --> [*]",
        )
        .expect("state");
        assert_eq!(st.kind(), MermaidDiagramKind::State);

        let cls = parse_mermaid(
            "classDiagram\n  class VaultStorage {\n    +docs: Vec~Doc~\n    +save_document() Result\n  }\n  LocalStorage --|> VaultStorage : implements",
        )
        .expect("class");
        assert_eq!(cls.kind(), MermaidDiagramKind::Class);
        if let MermaidDiagram::Class(cd) = cls {
            assert_eq!(cd.classes[0].fields[0], "+docs: Vec<Doc>");
        }

        let er = parse_mermaid(
            "erDiagram\n  VAULT ||--o{ DOCUMENT : contains\n  DOCUMENT {\n    string id PK\n    string path\n  }",
        )
        .expect("er");
        assert_eq!(er.kind(), MermaidDiagramKind::Er);

        let pie = parse_mermaid(
            "pie showData\n  title 笔记分布\n  \"架构\" : 45\n  \"算法\" : 35\n  \"随笔\" : 20",
        )
        .expect("pie");
        assert_eq!(pie.kind(), MermaidDiagramKind::Pie);

        let mm = parse_mermaid("mindmap\n  root((Weftleaf))\n    编辑器\n      IME 安全\n    预览\n      LaTeX\n      Mermaid")
            .expect("mindmap");
        assert_eq!(mm.kind(), MermaidDiagramKind::Mindmap);

        let gantt = parse_mermaid(
            "gantt\n  title 发布计划\n  dateFormat YYYY-MM-DD\n  section 核心\n  解析器 :done, p1, 2026-12-01, 3d\n  渲染器 :active, p2, after p1, 4d",
        )
        .expect("gantt");
        assert_eq!(gantt.kind(), MermaidDiagramKind::Gantt);
    }

    #[test]
    fn reports_honest_errors_for_unsupported_or_empty_diagrams() {
        assert!(matches!(
            parse_mermaid("   \n  "),
            Err(MermaidParseError::Empty)
        ));
        assert!(matches!(
            parse_mermaid("quadrantChart\n  title Demo"),
            Err(MermaidParseError::UnsupportedDiagram { .. })
        ));
        assert!(matches!(
            parse_mermaid("not_a_diagram\n  foo --> bar"),
            Err(MermaidParseError::Syntax { line: 1, .. })
        ));
    }

    #[test]
    fn handles_frontmatter_directives_multi_target_cycles_and_unicode() {
        let src = r#"---
title: 中文标题：工作流
---
%%{init: {'theme': 'base'}}%%
flowchart RL
  输入 & 配置 -->|校验| 处理["核心引擎<br/>UTF-8 安全"]
  处理 --> 处理
  处理 -.->|重试| 输入
"#;
        let MermaidDiagram::Flowchart(fc) = parse_mermaid(src).expect("should parse") else {
            panic!("expected flowchart");
        };
        assert_eq!(fc.title.as_deref(), Some("中文标题：工作流"));
        assert_eq!(fc.direction, FlowDirection::RL);
        assert_eq!(fc.nodes.len(), 3);
        assert_eq!(fc.nodes[2].label, "核心引擎\nUTF-8 安全");
        assert_eq!(fc.edges.len(), 4);
        assert_eq!(fc.edges[2].from, "处理");
        assert_eq!(fc.edges[2].to, "处理");
        assert_eq!(fc.edges[3].line_style, EdgeLineStyle::Dotted);
    }

    #[test]
    fn enforces_bounded_node_limit_on_pathological_input() {
        let mut src = String::from("flowchart TD\n");
        for i in 0..450 {
            src.push_str(&format!("  N{i} --> N{}\n", i + 1));
        }
        assert!(matches!(
            parse_mermaid(&src),
            Err(MermaidParseError::TooLarge { .. })
        ));
    }

    #[test]
    fn invalid_diagram_falls_back_to_source_without_changing_the_preference() {
        let selected = MermaidDisplayMode::Diagram;
        assert_eq!(selected.effective(false), MermaidDisplayMode::Source);
        assert_eq!(selected.effective(true), MermaidDisplayMode::Diagram);
        assert_eq!(
            selected.toggle().effective(true),
            MermaidDisplayMode::Source
        );
    }
}
