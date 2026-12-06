// SPDX-License-Identifier: MIT OR Apache-2.0
//! B9: dependency-graph rendering (mermaid / dot).
//!
//! The node set and edges are computed in [`crate::store`]; this module is
//! pure formatting so it is easy to test.

/// Output dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mermaid,
    Dot,
}

impl Format {
    pub fn parse(value: &str) -> Option<Format> {
        match value.trim().to_lowercase().as_str() {
            "mermaid" => Some(Format::Mermaid),
            "dot" => Some(Format::Dot),
            _ => None,
        }
    }
}

/// One node: its task id and title (kept separate from the node alias).
#[derive(Debug, Clone)]
pub struct GraphNode {
    pub id: String,
    pub title: String,
}

/// A project's subgraph: nodes plus edges as index pairs into `nodes`.
#[derive(Debug, Clone)]
pub struct GraphProject {
    pub id: i64,
    pub name: String,
    pub nodes: Vec<GraphNode>,
    /// `(blocker_index, task_index)`.
    pub edges: Vec<(usize, usize)>,
}

/// Replace the graph-hostile characters and collapse whitespace runs. Mermaid
/// uses numeric entity references; dot uses backslash escapes.
pub fn escape(format: Format, value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;
    for c in value.chars() {
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        match c {
            '"' => out.push_str(if format == Format::Mermaid {
                "#quot;"
            } else {
                "\\\""
            }),
            '[' => out.push_str(if format == Format::Mermaid {
                "#91;"
            } else {
                "\\["
            }),
            ']' => out.push_str(if format == Format::Mermaid {
                "#93;"
            } else {
                "\\]"
            }),
            '(' => out.push_str(if format == Format::Mermaid {
                "#40;"
            } else {
                "\\("
            }),
            ')' => out.push_str(if format == Format::Mermaid {
                "#41;"
            } else {
                "\\)"
            }),
            '`' => out.push_str(if format == Format::Mermaid {
                "#96;"
            } else {
                "\\`"
            }),
            '#' => out.push_str(if format == Format::Mermaid {
                "#35;"
            } else {
                "\\#"
            }),
            ';' => out.push_str(if format == Format::Mermaid {
                "#59;"
            } else {
                "\\;"
            }),
            '|' => out.push_str(if format == Format::Mermaid {
                "#124;"
            } else {
                "\\|"
            }),
            // A backslash can swallow the next character; `<` opens an HTML
            // tag in a mermaid label.
            '\\' => out.push_str(if format == Format::Mermaid {
                "#92;"
            } else {
                "\\\\"
            }),
            '<' => out.push_str(if format == Format::Mermaid {
                "#60;"
            } else {
                "<"
            }),
            _ => out.push(c),
        }
    }
    out
}

/// Render one or more project subgraphs. Node aliases (`n<gid>`) are global so
/// edges never collide across subgraphs.
pub fn render(format: Format, projects: &[GraphProject], truncated: bool) -> String {
    match format {
        Format::Mermaid => render_mermaid(projects, truncated),
        Format::Dot => render_dot(projects, truncated),
    }
}

fn render_mermaid(projects: &[GraphProject], truncated: bool) -> String {
    let mut out = String::new();
    let header = if projects.len() == 1 {
        format!("%% project: {}", escape(Format::Mermaid, &projects[0].name))
    } else {
        format!("%% projects: {}", projects.len())
    };
    out.push_str(&header);
    out.push('\n');
    out.push_str("flowchart TD\n");

    let mut gid = 0usize;
    let mut alias: Vec<Vec<usize>> = Vec::with_capacity(projects.len());
    for project in projects {
        let mut gids = Vec::with_capacity(project.nodes.len());
        if projects.len() > 1 {
            out.push_str(&format!(
                "    subgraph p{}[\"{}\"]\n",
                project.id,
                escape(Format::Mermaid, &project.name)
            ));
        }
        for node in &project.nodes {
            let indent = if projects.len() > 1 {
                "        "
            } else {
                "    "
            };
            out.push_str(&format!(
                "{indent}n{gid}[\"#{} {}\"]\n",
                escape(Format::Mermaid, &node.id),
                escape(Format::Mermaid, &node.title)
            ));
            gids.push(gid);
            gid += 1;
        }
        if projects.len() > 1 {
            out.push_str("    end\n");
        }
        alias.push(gids);
    }
    for (pi, project) in projects.iter().enumerate() {
        for (from, to) in &project.edges {
            out.push_str(&format!(
                "    n{} --> n{}\n",
                alias[pi][*from], alias[pi][*to]
            ));
        }
    }
    if truncated {
        out.push_str("%% truncated: true\n");
    }
    out
}

fn render_dot(projects: &[GraphProject], truncated: bool) -> String {
    let mut out = String::new();
    let header = if projects.len() == 1 {
        format!("// project: {}", escape(Format::Dot, &projects[0].name))
    } else {
        format!("// projects: {}", projects.len())
    };
    out.push_str(&header);
    out.push('\n');
    out.push_str("digraph tsumugi {\n");
    out.push_str("    rankdir=TB;\n");

    let mut gid = 0usize;
    let mut alias: Vec<Vec<usize>> = Vec::with_capacity(projects.len());
    for project in projects {
        let mut gids = Vec::with_capacity(project.nodes.len());
        let multi = projects.len() > 1;
        if multi {
            out.push_str(&format!("    subgraph cluster_{} {{\n", project.id));
            out.push_str(&format!(
                "        label=\"{}\";\n",
                escape(Format::Dot, &project.name)
            ));
        }
        for node in &project.nodes {
            let indent = if multi { "        " } else { "    " };
            out.push_str(&format!(
                "{indent}n{gid} [label=\"#{} {}\"];\n",
                escape(Format::Dot, &node.id),
                escape(Format::Dot, &node.title)
            ));
            gids.push(gid);
            gid += 1;
        }
        if multi {
            out.push_str("    }\n");
        }
        alias.push(gids);
    }
    for (pi, project) in projects.iter().enumerate() {
        for (from, to) in &project.edges {
            out.push_str(&format!(
                "    n{} -> n{};\n",
                alias[pi][*from], alias[pi][*to]
            ));
        }
    }
    if truncated {
        out.push_str("    // truncated: true;\n");
    }
    out.push_str("}\n");
    out
}
