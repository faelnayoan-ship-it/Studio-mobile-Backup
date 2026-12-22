//! MCP tools for the Map Copier: load a place file or Place ID as the
//! source, look at its tree, and copy parts of it into the open place.
//! A Place ID only downloads when the signed-in account may get the file;
//! a refusal comes back as an error, never as a success.

use std::time::Duration;

use serde_json::{json, Value as J};

use super::server::ToolResult;
use super::settings::Group;
use super::tools::ToolDef;
use super::{Op, Step};
use crate::app::Editor;
use crate::map_copier::Mode;

type R<T> = Result<T, String>;

pub static TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "map_copier_load",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Map Copier: loads the source to copy from, either a place/model file on the device (`file`) or a Roblox place (`place_id` or a roblox.com game `link`) downloaded with the signed-in account. Roblox only allows it for places the account owns or may edit/copy; otherwise this returns the refusal. Nothing enters the open place yet. Returns the source's name, object counts and top level.",
        props: r#"{"file": {"type": "string", "description": "Path of a .rbxl/.rbxlx/.rbxm/.rbxmx file"}, "place_id": {"type": "integer"}, "link": {"type": "string"}}"#,
        required: &[],
    },
    ToolDef {
        name: "map_copier_tree",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Map Copier: the loaded source's objects as a tree (name, class, descendant count, how many are ticked), down to `depth` levels (default 2).",
        props: r#"{"depth": {"type": "integer"}}"#,
        required: &[],
    },
    ToolDef {
        name: "map_copier_import",
        group: Group::Edit,
        write: true,
        doc_write: true,
        description: "Map Copier: copies from the loaded source into the open place as one undo step, keeping names, structure, positions and Ref links; names that already exist get \"(2)\"; the person's objects are never deleted. `mode`: all, map (Workspace without Terrain/Camera/scripts), script, terrain, or selected (then give `select`: paths like \"Workspace/House\", each with its whole subtree). Scripts are never run by the import; by default they come in disabled (`disable_scripts`). Existing terrain is kept unless `replace_terrain`. Only copy maps the person owns or has permission to copy. Returns what really entered the place.",
        props: r#"{"mode": {"type": "string", "description": "all (default), map, script, terrain or selected"}, "select": {"type": "array", "items": {"type": "string"}}, "disable_scripts": {"type": "boolean", "description": "Default true"}, "replace_terrain": {"type": "boolean", "description": "Default false"}}"#,
        required: &[],
    },
];

impl Editor {
    pub(crate) fn mcp_map_copier(&mut self, tool: &str, a: &J) -> R<Step> {
        match tool {
            "map_copier_load" => {
                if self.ui.map_copier.source.is_some() {
                    self.ui.map_copier.source = None;
                }
                self.ui.map_copier.error = None;
                if let Some(f) = a.get("file").and_then(|v| v.as_str()) {
                    let p = std::path::PathBuf::from(f);
                    if !p.is_file() {
                        return Err(format!("{f} is not a file"));
                    }
                    self.map_copier_load_file(p);
                } else if let Some(id) = a.get("place_id").and_then(|v| v.as_u64()) {
                    self.ui.map_copier.input = id.to_string();
                    self.map_copier_load_place();
                } else if let Some(l) = a.get("link").and_then(|v| v.as_str()) {
                    self.ui.map_copier.input = l.to_string();
                    self.map_copier_load_place();
                } else {
                    return Err("give \"file\", \"place_id\" or \"link\"".into());
                }
                Ok(Step::Wait(Op::MapCopier { import: false }, Duration::from_secs(150)))
            }
            "map_copier_tree" => {
                let depth = a.get("depth").and_then(|v| v.as_u64()).unwrap_or(2).min(12) as u16;
                let Some(src) = self.ui.map_copier.source.as_ref() else {
                    return Err("no source loaded: call map_copier_load first".into());
                };
                Ok(Step::Done(ToolResult::json(&src.tree_json(depth, 400))))
            }
            "map_copier_import" => {
                self.mcp_writable_pub()?;
                let mode = match a.get("mode").and_then(|v| v.as_str()).unwrap_or("all") {
                    "all" => Mode::All,
                    "map" => Mode::Map,
                    "script" | "scripts" => Mode::Script,
                    "terrain" => Mode::Terrain,
                    "selected" => Mode::Selected,
                    m => return Err(format!("unknown mode {m:?}: all, map, script, terrain or selected")),
                };
                let select: Vec<String> = a
                    .get("select")
                    .and_then(|v| v.as_array())
                    .map(|l| l.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                {
                    let mc = &mut self.ui.map_copier;
                    mc.mode = mode;
                    if let Some(v) = a.get("disable_scripts").and_then(|v| v.as_bool()) {
                        mc.disable_scripts = v;
                    }
                    mc.replace_terrain = a.get("replace_terrain").and_then(|v| v.as_bool()).unwrap_or(false);
                    let Some(src) = mc.source.as_mut() else {
                        return Err("no source loaded: call map_copier_load first".into());
                    };
                    src.apply_mode(mode);
                    if mode == Mode::Selected {
                        src.select_paths(&select)?;
                    }
                    if src.selected() == 0 {
                        return Err("nothing is ticked for that mode in this source".into());
                    }
                }
                self.map_copier_begin_import();
                Ok(Step::Wait(Op::MapCopier { import: true }, Duration::from_secs(300)))
            }
            _ => Err(format!("unknown tool {tool}")),
        }
    }

    pub(crate) fn mcp_map_copier_poll(&mut self, import: bool) -> Option<ToolResult> {
        let mc = &self.ui.map_copier;
        if mc.job_running() {
            return None;
        }
        if let Some(e) = &mc.error {
            return Some(ToolResult::error(e.clone()));
        }
        if import {
            let (ok, head, details) = mc.notice.clone()?;
            let mut r = ToolResult::json(&json!({ "ok": ok, "result": head, "details": details }));
            r.is_error = !ok;
            return Some(r);
        }
        let src = mc.source.as_ref()?;
        Some(ToolResult::json(&src.summary_json()))
    }
}
