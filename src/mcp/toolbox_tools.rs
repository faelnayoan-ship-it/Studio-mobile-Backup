//! MCP tools for the Toolbox (search the Creator Store, insert an asset by id)
//! and the Plugin Manager (list, check, enable / disable, install, remove).
//!
//! The Toolbox needs the Roblox account the editor is signed in to; without
//! one these tools say so. Inserts never run an asset's scripts unasked: a
//! model with scripts by someone else is refused unless the call allows it
//! (`allow_scripts`), and paid assets are never bought.

use std::time::Duration;

use serde_json::{json, Value as J};

use super::server::ToolResult;
use super::settings::Group;
use super::tools::ToolDef;
use super::{tree, Op, Step};
use crate::app::Editor;
use crate::toolbox::insert::Target;
use crate::toolbox::Ask;

type R<T> = Result<T, String>;

const CATEGORIES: &str = "models, audio, images (decals), meshes, plugins, fonts, video, animations, packages";

pub static TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "toolbox_search",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Toolbox: searches the Roblox Creator Store as the signed-in account (models, meshes, images, audio, plugins, ...) and returns up to 30 results: id, name and asset type. Needs the account signed in. Use the id with toolbox_insert.",
        props: r#"{"query": {"type": "string"}, "category": {"type": "string", "description": "models (default), audio, images, meshes, plugins, fonts, video, animations or packages"}}"#,
        required: &["query"],
    },
    ToolDef {
        name: "toolbox_insert",
        group: Group::Edit,
        write: true,
        doc_write: true,
        description: "Toolbox: inserts an asset by id into the place (a model, mesh, decal, ...). Plugins are installed instead. A model with scripts from someone else is refused unless `allow_scripts` is true (only after the person agreed): those scripts would run in games. Paid assets are never bought. Returns what was inserted.",
        props: r#"{"asset_id": {"type": "integer"}, "parent": {"type": "string", "description": "Where to put it (an instance path); default: in front of the camera / Workspace"}, "allow_scripts": {"type": "boolean", "description": "Default false"}}"#,
        required: &["asset_id"],
    },
    ToolDef {
        name: "plugin_manager_list",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Plugin Manager: every plugin the editor knows (local files and installed Creator Store plugins): id, name, whether enabled, loaded now, its file present, the last error, version and whether an update exists. Use it to check which plugins work.",
        props: "{}",
        required: &[],
    },
    ToolDef {
        name: "plugin_manager_set_enabled",
        group: Group::Edit,
        write: true,
        doc_write: false,
        description: "Plugin Manager: turns an installed plugin on or off, live (loads or unloads it now). `id` is from plugin_manager_list.",
        props: r#"{"id": {"type": "string"}, "enabled": {"type": "boolean"}}"#,
        required: &["id", "enabled"],
    },
    ToolDef {
        name: "plugin_manager_install",
        group: Group::Edit,
        write: true,
        doc_write: false,
        description: "Plugin Manager: installs a free Creator Store plugin by asset id (find ids with toolbox_search, category plugins) and turns it on. Plugins run code in the editor: only install ones the person asked for.",
        props: r#"{"asset_id": {"type": "integer"}}"#,
        required: &["asset_id"],
    },
    ToolDef {
        name: "plugin_manager_remove",
        group: Group::Edit,
        write: true,
        doc_write: false,
        description: "Plugin Manager: uninstalls a Creator Store plugin by asset id.",
        props: r#"{"asset_id": {"type": "integer"}}"#,
        required: &["asset_id"],
    },
];

fn category_key(c: &str) -> R<&'static str> {
    Ok(match c.trim().to_ascii_lowercase().as_str() {
        "" | "model" | "models" => "models",
        "audio" | "sound" | "sounds" | "music" => "audio",
        "image" | "images" | "decal" | "decals" => "images",
        "mesh" | "meshes" | "meshpart" | "meshparts" => "meshes",
        "plugin" | "plugins" => "plugins",
        "font" | "fonts" => "fonts",
        "video" | "videos" => "video",
        "animation" | "animations" => "animations",
        "package" | "packages" => "packages",
        other => return Err(format!("unknown category \"{other}\" (use {CATEGORIES})")),
    })
}

impl Editor {
    pub(crate) fn mcp_toolbox_call(&mut self, tool: &str, a: &J) -> R<Step> {
        match tool {
            "toolbox_search" => {
                let q = a.get("query").and_then(|v| v.as_str()).map(str::trim).filter(|q| !q.is_empty()).ok_or("missing \"query\"")?;
                if q.contains(':') {
                    return Err("\"query\" can't contain a colon; search for the words".into());
                }
                let cat = category_key(a.get("category").and_then(|v| v.as_str()).unwrap_or(""))?;
                self.toolbox_need_account()?;
                let key = format!("search_{cat}_{q}");
                self.toolbox.harness.remove(&key);
                self.toolbox_action(&format!("toolbox:search:{cat}:{q}"));
                Ok(Step::Wait(Op::Toolbox { key, id: 0, parent: None, allow_scripts: false, begun: false }, Duration::from_secs(60)))
            }
            "toolbox_insert" | "plugin_manager_install" => {
                let id = a.get("asset_id").and_then(|v| v.as_u64()).filter(|i| *i > 0).ok_or("\"asset_id\" must be a positive integer")?;
                let parent = match a.get("parent").and_then(|p| p.as_str()) {
                    Some(p) => Some(self.mcp_resolve_pub(p)?),
                    None => None,
                };
                self.toolbox_need_account()?;
                if tool == "toolbox_insert" {
                    self.mcp_writable_pub()?;
                }
                for k in [format!("insert_{id}"), format!("install_{id}")] {
                    self.toolbox.harness.remove(&k);
                }
                self.toolbox.assets.remove(&id);
                self.toolbox.missing.remove(&id);
                self.toolbox.want_details(vec![id]);
                let allow = a.get("allow_scripts").and_then(|v| v.as_bool()).unwrap_or(false);
                Ok(Step::Wait(Op::Toolbox { key: format!("insert_{id}"), id, parent, allow_scripts: allow, begun: false }, Duration::from_secs(180)))
            }
            _ => Err(format!("Unknown tool {tool}")),
        }
    }

    fn toolbox_need_account(&self) -> R<()> {
        if self.game.account.shared_client().is_none() {
            return Err("The Toolbox needs a Roblox account: sign in from the account menu in the editor first.".into());
        }
        Ok(())
    }

    /// One frame of a Toolbox call.
    pub(crate) fn mcp_toolbox_poll(&mut self, key: &str, id: u64, parent: Option<rbx_dom_weak::types::Ref>, allow_scripts: bool, begun: &mut bool) -> Option<ToolResult> {
        // A search: the harness gets its answer when the list loaded.
        if id == 0 {
            let v = self.toolbox.harness.get(key)?;
            if v.get("pending").is_some() {
                return None;
            }
            let v = v.clone();
            if v.get("ok").and_then(|o| o.as_bool()) == Some(false) {
                return Some(ToolResult::error(v.get("error").and_then(|e| e.as_str()).unwrap_or("The search failed").to_string()));
            }
            return Some(ToolResult::json(&json!({ "total": v.get("total"), "results": v.get("results") })));
        }
        // Questions the insert asks are answered here, never by the person's
        // absent hand: scripts only when allowed, no buying.
        if let Some(ask) = &self.toolbox.ask {
            let (answer, refuse): (bool, Option<String>) = match ask {
                Ask::Scripts { count, .. } if !allow_scripts => (false, Some(format!("The asset contains {count} script(s) by someone else, which would run in games. Not inserted. Call again with allow_scripts true only if the person agrees."))),
                Ask::Scripts { .. } => (true, None),
                Ask::ToolHome { .. } => (true, None),
                Ask::Paid { .. } => (false, Some("The asset is paid; STUDIO MOBILE never buys assets. Not inserted.".into())),
                Ask::GetPlugin { .. } => (false, Some("The plugin isn't owned by the account yet; use plugin_manager_install for free plugins.".into())),
            };
            self.toolbox_answer(answer, false);
            if let Some(why) = refuse {
                return Some(ToolResult::error(why));
            }
            return None;
        }
        if !*begun {
            let known = self.toolbox.asset(id).is_some_and(|a| a.detailed || a.type_id != 0);
            if self.toolbox.missing.contains(&id) {
                return Some(ToolResult::error(format!("Asset {id} wasn't found (or isn't available to this account).")));
            }
            if !known {
                return None;
            }
            *begun = true;
            let target = parent.map(Target::Parent).unwrap_or(Target::Click);
            self.toolbox_insert(id, target);
            return None;
        }
        for k in [key.to_string(), format!("install_{id}")] {
            if let Some(v) = self.toolbox.harness.get(&k) {
                let v = v.clone();
                return Some(if v.get("ok").and_then(|o| o.as_bool()) == Some(false) {
                    ToolResult::error(v.get("error").and_then(|e| e.as_str()).unwrap_or("The insert failed").to_string())
                } else {
                    ToolResult::json(&v)
                });
            }
        }
        None
    }

    // ---- plugin manager (answers at once)

    pub(crate) fn mcp_plugin_manager(&mut self, tool: &str, a: &J) -> R<ToolResult> {
        match tool {
            "plugin_manager_list" => {
                let loaded = self.plugin_store.runtime.loaded();
                let list: Vec<J> = self
                    .plugin_store
                    .store
                    .list()
                    .iter()
                    .map(|p| {
                        json!({
                            "id": p.id, "name": p.name, "kind": p.kind_label(), "enabled": p.enabled,
                            "loaded": loaded.contains(&p.id), "file_present": p.present, "moderated": p.moderated,
                            "asset_id": p.asset_id, "creator": p.creator, "version": p.version,
                            "update_available": p.has_update(),
                            "busy": self.plugin_store.busy.contains(&p.id),
                            "error": self.plugin_store.errors.get(&p.id),
                            "healthy": p.present && !p.moderated && self.plugin_store.errors.get(&p.id).is_none() && (!p.enabled || loaded.contains(&p.id)),
                        })
                    })
                    .collect();
                Ok(ToolResult::json(&json!({ "plugins_loading_on": self.plugin_store.loading_on(), "plugins": list })))
            }
            "plugin_manager_set_enabled" => {
                let id = a.get("id").and_then(|v| v.as_str()).ok_or("missing \"id\"")?.to_string();
                let on = a.get("enabled").and_then(|v| v.as_bool()).ok_or("missing \"enabled\"")?;
                if self.plugin_store.store.list().iter().all(|p| p.id != id) {
                    return Err(format!("No plugin \"{id}\" (see plugin_manager_list)"));
                }
                let client = self.game.account.shared_client();
                self.plugin_store.set_enabled(client, &id, on);
                Ok(ToolResult::json(&json!({ "id": id, "enabled": on, "error": self.plugin_store.errors.get(&id) })))
            }
            "plugin_manager_remove" => {
                let id = a.get("asset_id").and_then(|v| v.as_u64()).ok_or("\"asset_id\" must be an integer")?;
                if !self.plugin_store.store.is_installed(id) && self.plugin_store.store.get(&crate::plugin_store::cloud_id(id)).is_none() {
                    return Err(format!("Plugin {id} isn't installed"));
                }
                let client = self.game.account.shared_client();
                self.plugin_store.remove_with_sync(client, id);
                Ok(ToolResult::json(&json!({ "removed": id })))
            }
            _ => Err(format!("Unknown tool {tool}")),
        }
    }

    pub(crate) fn mcp_resolve_pub(&self, p: &str) -> R<rbx_dom_weak::types::Ref> {
        tree::resolve(&self.game.doc, p)
    }

    pub(crate) fn mcp_writable_pub(&self) -> R<()> {
        if self.game.play.is_some() || self.game.is_starting_play() {
            return Err("Play is running: call stop first (an edit now would be lost at Stop).".into());
        }
        Ok(())
    }
}
