//! **Map Copier**: copies the contents of a Roblox place (or model) file into
//! the place that is open in the editor.
//!
//! Sources, all of them real:
//! * a `.rbxl` / `.rbxlx` / `.rbxm` / `.rbxmx` file the person picks;
//! * a place ID or game link, downloaded with the signed-in Roblox account
//!   through the same asset delivery the "Open from Roblox" flow uses. Roblox
//!   decides who may download a place: only places the account owns or may
//!   edit/copy come through. Nothing here bypasses that, and a refusal is
//!   reported as a refusal.
//!
//! The source is read into a lightweight tree (names, classes, nesting) that
//! the window shows with check boxes. Importing decodes the source again on a
//! worker thread, drops everything that is not ticked, and moves the rest into
//! the open place through `Document::paste_dom_groups` (one undo step, Ref
//! links kept, services merged, scripts never run by an import).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use egui::{Color32, RichText};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, Ustr, WeakDom};
use rustudio_core::doc::{self, DocKind, Document};

use crate::app::Editor;
use crate::i18n::tr;
use crate::studio_ui::theme;

// ------------------------------------------------------------------ the tree

/// One instance of the source, in depth-first order.
pub struct Node {
    pub name: String,
    pub class: String,
    pub depth: u16,
    /// Index one past this node's last descendant.
    pub end: u32,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Stats {
    pub total: usize,
    pub parts: usize,
    pub mesh_parts: usize,
    pub unions: usize,
    pub models: usize,
    pub scripts: usize,
    pub sounds: usize,
    pub guis: usize,
    pub terrain: bool,
}

pub struct Tree {
    pub nodes: Vec<Node>,
    pub is_place: bool,
    pub stats: Stats,
}

fn is_script_class(c: &str) -> bool {
    matches!(c, "Script" | "LocalScript" | "ModuleScript")
}

/// Instances in depth-first order: the order both `flatten` and `Prepared`
/// number them by, so a tick in the window means the same instance after the
/// source is decoded again.
fn preorder(dom: &WeakDom) -> Vec<Ref> {
    let mut out = Vec::new();
    let mut stack: Vec<Ref> = dom.root().children().iter().rev().copied().collect();
    while let Some(r) = stack.pop() {
        let Some(i) = dom.get_by_ref(r) else { continue };
        out.push(r);
        stack.extend(i.children().iter().rev().copied());
    }
    out
}

pub fn flatten(dom: &WeakDom) -> Tree {
    enum Item {
        Enter(Ref, u16),
        Exit(usize),
    }
    let mut nodes: Vec<Node> = Vec::new();
    let mut stats = Stats::default();
    let mut stack: Vec<Item> = dom
        .root()
        .children()
        .iter()
        .rev()
        .map(|r| Item::Enter(*r, 0))
        .collect();
    while let Some(item) = stack.pop() {
        match item {
            Item::Enter(r, depth) => {
                let Some(i) = dom.get_by_ref(r) else { continue };
                let class = i.class.as_str();
                stats.total += 1;
                if class == "MeshPart" {
                    stats.mesh_parts += 1;
                } else if matches!(class, "UnionOperation" | "NegateOperation") {
                    stats.unions += 1;
                } else if class != "Terrain" && doc::is_a(class, "BasePart") {
                    stats.parts += 1;
                }
                if class == "Model" {
                    stats.models += 1;
                }
                if is_script_class(class) {
                    stats.scripts += 1;
                }
                if class == "Sound" {
                    stats.sounds += 1;
                }
                if class == "ScreenGui" || class == "SurfaceGui" || class == "BillboardGui" {
                    stats.guis += 1;
                }
                if class == "Terrain" {
                    stats.terrain = true;
                }
                let idx = nodes.len();
                nodes.push(Node {
                    name: i.name.clone(),
                    class: class.to_string(),
                    depth,
                    end: 0,
                });
                stack.push(Item::Exit(idx));
                for c in i.children().iter().rev() {
                    stack.push(Item::Enter(*c, depth.saturating_add(1)));
                }
            }
            Item::Exit(idx) => nodes[idx].end = nodes.len() as u32,
        }
    }
    let is_place = nodes.iter().any(|n| n.depth == 0 && doc::is_service(&n.class));
    Tree { nodes, is_place, stats }
}

// ------------------------------------------------------------------- modes

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    All,
    Map,
    Model,
    Folder,
    Script,
    Terrain,
    Selected,
}

impl Mode {
    const ALL: [Mode; 7] = [
        Mode::All,
        Mode::Map,
        Mode::Model,
        Mode::Folder,
        Mode::Script,
        Mode::Terrain,
        Mode::Selected,
    ];

    fn label(self) -> &'static str {
        match self {
            Mode::All => "COPY ALL",
            Mode::Map => "COPY MAP",
            Mode::Model => "COPY MODEL",
            Mode::Folder => "COPY FOLDER",
            Mode::Script => "COPY SCRIPT",
            Mode::Terrain => "COPY TERRAIN",
            Mode::Selected => "COPY SELECTED",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Mode::All => "Everything in the source is ticked.",
            Mode::Map => "The map and its buildings: Workspace without Terrain, Camera and scripts.",
            Mode::Model => "Only Models are listed: tick the ones to copy.",
            Mode::Folder => "Only Folders are listed: tick the ones to copy.",
            Mode::Script => "Every Script, LocalScript and ModuleScript is ticked, with the folders that hold them.",
            Mode::Terrain => "Only the terrain (its voxels, materials and water settings) is ticked.",
            Mode::Selected => "Tick exactly what you want.",
        }
    }

    /// Classes that are the only ones listed in the tree (Model / Folder modes).
    fn list_only(self) -> Option<&'static str> {
        match self {
            Mode::Model => Some("Model"),
            Mode::Folder => Some("Folder"),
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ state

pub struct Source {
    pub title: String,
    pub creator: String,
    pub place_id: Option<u64>,
    pub path: PathBuf,
    pub from_cache: bool,
    pub bytes: u64,
    pub tree: Tree,
    pub thumb: Option<egui::TextureHandle>,
    pub checked: Vec<bool>,
    prefix: Vec<u32>,
    dirty: bool,
    pub expanded: HashSet<u32>,
    visible: Vec<u32>,
    vis_dirty: bool,
    listed: Vec<bool>,
}

impl Source {
    fn new(l: Loaded, ctx: &egui::Context) -> Self {
        let n = l.tree.nodes.len();
        let thumb = l.thumb.map(|(w, h, rgba)| {
            ctx.load_texture(
                "map_copier_thumb",
                egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba),
                egui::TextureOptions::LINEAR,
            )
        });
        let mut expanded = HashSet::new();
        for (i, node) in l.tree.nodes.iter().enumerate() {
            if node.depth == 0 && node.class == "Workspace" {
                expanded.insert(i as u32);
            }
        }
        let mut s = Source {
            title: l.title,
            creator: l.creator,
            place_id: l.place_id,
            path: l.path,
            from_cache: l.from_cache,
            bytes: l.bytes,
            tree: l.tree,
            thumb,
            checked: vec![true; n],
            prefix: Vec::new(),
            dirty: true,
            expanded,
            visible: Vec::new(),
            vis_dirty: true,
            listed: Vec::new(),
        };
        s.refresh();
        s
    }

    fn refresh(&mut self) {
        if self.dirty {
            self.prefix.clear();
            self.prefix.reserve(self.checked.len() + 1);
            let mut acc = 0u32;
            self.prefix.push(0);
            for &c in &self.checked {
                acc += c as u32;
                self.prefix.push(acc);
            }
            self.dirty = false;
        }
    }

    pub fn selected(&self) -> usize {
        self.prefix.last().copied().unwrap_or(0) as usize
    }

    /// (ticked, total) in the subtree of `i`, itself included.
    fn count(&self, i: usize) -> (u32, u32) {
        let end = self.tree.nodes[i].end as usize;
        (self.prefix[end] - self.prefix[i], (end - i) as u32)
    }

    fn toggle(&mut self, i: usize) {
        let (c, t) = self.count(i);
        let v = c != t;
        let end = self.tree.nodes[i].end as usize;
        for b in &mut self.checked[i..end] {
            *b = v;
        }
        self.dirty = true;
        self.refresh();
    }

    fn set_all(&mut self, v: bool) {
        for b in &mut self.checked {
            *b = v;
        }
        self.dirty = true;
        self.refresh();
    }

    pub fn apply_mode(&mut self, mode: Mode) {
        let n = self.tree.nodes.len();
        let nodes = &self.tree.nodes;
        let mut bits = vec![false; n];
        match mode {
            Mode::All => bits.iter_mut().for_each(|b| *b = true),
            Mode::Map => {
                let mut i = 0;
                while i < n {
                    let node = &nodes[i];
                    if node.depth == 0 && node.class == "Workspace" {
                        let end = node.end as usize;
                        let mut j = i + 1;
                        while j < end {
                            let c = &nodes[j].class;
                            if c == "Terrain" || c == "Camera" || is_script_class(c) {
                                j = nodes[j].end as usize;
                                continue;
                            }
                            bits[j] = true;
                            j += 1;
                        }
                        i = end;
                    } else {
                        i += 1;
                    }
                }
                if !self.tree.is_place {
                    for (j, node) in nodes.iter().enumerate() {
                        bits[j] = !is_script_class(&node.class) && node.class != "Terrain";
                    }
                }
            }
            Mode::Script => {
                for (j, node) in nodes.iter().enumerate() {
                    bits[j] = is_script_class(&node.class);
                }
            }
            Mode::Terrain => {
                for (j, node) in nodes.iter().enumerate() {
                    bits[j] = node.class == "Terrain";
                }
            }
            Mode::Model | Mode::Folder | Mode::Selected => {}
        }
        self.checked = bits;
        self.dirty = true;
        // Which rows the tree lists.
        self.listed = match mode.list_only() {
            None => Vec::new(),
            Some(class) => {
                let mut has = vec![false; n];
                for i in (0..n).rev() {
                    let own = nodes[i].class == class;
                    let child_hit = {
                        let mut hit = false;
                        let mut j = i + 1;
                        let end = nodes[i].end as usize;
                        while j < end {
                            if has[j] {
                                hit = true;
                                break;
                            }
                            j = nodes[j].end as usize;
                        }
                        hit
                    };
                    has[i] = own || child_hit;
                }
                has
            }
        };
        self.vis_dirty = true;
        self.refresh();
    }


    /// Ticks the subtrees at `paths` ("Workspace/House", names joined by "/").
    pub fn select_paths(&mut self, paths: &[String]) -> Result<(), String> {
        for p in paths {
            let mut idx: Option<usize> = None;
            let mut range = 0..self.tree.nodes.len();
            for part in p.split('/').filter(|s| !s.is_empty()) {
                let mut j = range.start;
                let mut found = None;
                while j < range.end {
                    if self.tree.nodes[j].name == part {
                        found = Some(j);
                        break;
                    }
                    j = self.tree.nodes[j].end as usize;
                }
                let Some(f) = found else { return Err(format!("no object at \"{p}\" in the source")) };
                idx = Some(f);
                range = (f + 1)..(self.tree.nodes[f].end as usize);
            }
            let Some(i) = idx else { return Err("empty path".into()) };
            let end = self.tree.nodes[i].end as usize;
            for b in &mut self.checked[i..end] {
                *b = true;
            }
        }
        self.dirty = true;
        self.refresh();
        Ok(())
    }

    pub fn summary_json(&self) -> serde_json::Value {
        let s = &self.tree.stats;
        serde_json::json!({
            "title": self.title, "creator": self.creator, "place_id": self.place_id,
            "kind": if self.tree.is_place { "place" } else { "model" },
            "objects": s.total, "parts": s.parts, "mesh_parts": s.mesh_parts, "unions": s.unions,
            "models": s.models, "scripts": s.scripts, "sounds": s.sounds, "guis": s.guis, "terrain": s.terrain,
            "top_level": self.tree.nodes.iter().enumerate().filter(|(_, n)| n.depth == 0)
                .map(|(i, n)| serde_json::json!({"name": n.name, "class": n.class, "objects": n.end as usize - i})).collect::<Vec<_>>(),
        })
    }

    pub fn tree_json(&self, depth: u16, limit: usize) -> serde_json::Value {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.tree.nodes.len() && out.len() < limit {
            let n = &self.tree.nodes[i];
            if n.depth <= depth {
                let (c, t) = self.count(i);
                out.push(serde_json::json!({"depth": n.depth, "name": n.name, "class": n.class, "objects": t, "ticked": c}));
                i += 1;
            } else {
                i = n.end as usize;
            }
        }
        serde_json::json!({"nodes": out, "truncated": out.len() >= limit})
    }

    fn rebuild_visible(&mut self) {
        self.visible.clear();
        let n = self.tree.nodes.len();
        let mut i = 0;
        while i < n {
            if !self.listed.is_empty() && !self.listed[i] {
                i = self.tree.nodes[i].end as usize;
                continue;
            }
            self.visible.push(i as u32);
            if self.expanded.contains(&(i as u32)) {
                i += 1;
            } else {
                i = self.tree.nodes[i].end as usize;
            }
        }
        self.vis_dirty = false;
    }
}

struct Loaded {
    title: String,
    creator: String,
    place_id: Option<u64>,
    path: PathBuf,
    from_cache: bool,
    bytes: u64,
    tree: Tree,
    thumb: Option<(usize, usize, Vec<u8>)>,
}

#[derive(Default, Clone, Debug)]
pub struct Report {
    pub stats: Stats,
    pub assets_roblox: usize,
    pub assets_builtin: usize,
    pub assets_local: Vec<String>,
    pub scripts_disabled: usize,
    pub terrain_applied: bool,
    pub terrain_skipped: bool,
    pub renamed: usize,
    pub inserted_roots: usize,
}

struct Prepared {
    dom: WeakDom,
    terrain: Option<Vec<(Ustr, Variant)>>,
    report: Report,
}

enum JobKind {
    Load,
    Import,
}

struct Job {
    kind: JobKind,
    rx: mpsc::Receiver<JobResult>,
    stage: Arc<AtomicU8>,
    started: Instant,
    label: String,
    stages: u8,
}

enum JobResult {
    Loaded(Box<Result<Loaded, String>>),
    Prepared(Box<Result<Prepared, String>>),
}

impl MapCopierState {
    pub fn log_line(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 60 {
            self.log.remove(0);
        }
    }

    pub fn job_running(&self) -> bool {
        self.job.is_some()
    }
}

pub struct MapCopierState {
    pub open: bool,
    pub input: String,
    pub mode: Mode,
    pub source: Option<Source>,
    job: Option<Job>,
    pub error: Option<String>,
    /// (success, headline, details)
    pub notice: Option<(bool, String, Vec<String>)>,
    /// What the copier did, newest last; shown in the window.
    pub log: Vec<String>,
    pub disable_scripts: bool,
    pub replace_terrain: bool,
    importing_next: bool,
}

impl Default for MapCopierState {
    fn default() -> Self {
        Self {
            open: false,
            input: String::new(),
            mode: Mode::All,
            source: None,
            job: None,
            error: None,
            notice: None,
            log: Vec::new(),
            disable_scripts: true,
            replace_terrain: false,
            importing_next: false,
        }
    }
}

fn cache_dir() -> PathBuf {
    rustudio_core::paths::data().join("map-copier")
}

fn fill(template: &str, args: &[&str]) -> String {
    let mut s = template.to_string();
    for a in args {
        s = s.replacen("{}", a, 1);
    }
    s
}

// ----------------------------------------------------------------- loading

/// The explanation for a refused or failed download of a place.
fn explain_download(place: u64, err: &str) -> String {
    let low = err.to_ascii_lowercase();
    let id = place.to_string();
    if low.contains("403")
        || low.contains("401")
        || low.contains("409")
        || low.contains("forbidden")
        || low.contains("unauthor")
        || low.contains("permission")
        || low.contains("not allowed")
        || low.contains("won't give")
        || low.contains("uncopylocked")
    {
        fill(
            tr("Roblox refused place {}: this account may not download it. Only places you own, places whose group/owner gave you edit access, or places the owner made copyable can be copied. This app does not bypass that. Roblox said: {}. Ask the owner for the .rbxl file and use Import File."),
            &[&id, err],
        )
    } else if low.contains("404") || low.contains("no such place") || low.contains("not found") {
        fill(
            tr("Roblox has no place with ID {}. Use the Place ID (the number in roblox.com/games/<ID>/…), not a Universe ID or an asset ID."),
            &[&id],
        )
    } else {
        fill(tr("Could not download place {}: {}"), &[&id, err])
    }
}

fn decode_source(bytes: &[u8], place: bool) -> Result<WeakDom, String> {
    if place {
        Document::decode_place_guarded(bytes)
    } else {
        Document::decode_guarded(bytes)
    }
}

fn looks_like_place(path: &Path, bytes: &[u8]) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "rbxl" || ext == "rbxlx" {
        return true;
    }
    if ext == "rbxm" || ext == "rbxmx" {
        return false;
    }
    // Place IDs download without a trustworthy name: a place's XML/binary
    // head carries a DataModel only as the tree root; sniff the tree.
    Document::decode_place_guarded(bytes)
        .map(|d| d.root().children().iter().any(|c| d.get_by_ref(*c).is_some_and(|i| doc::is_service(i.class.as_str()))))
        .unwrap_or(false)
}

/// Public, best-effort details for a place id: (name, creator, thumbnail).
fn place_details(place: u64) -> (Option<String>, Option<String>, Option<(usize, usize, Vec<u8>)>) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .build()
        .into();
    let get_json = |url: &str| -> Option<serde_json::Value> {
        agent.get(url).call().ok()?.body_mut().read_json().ok()
    };
    let Some(universe) = get_json(&format!("https://apis.roblox.com/universes/v1/places/{place}/universe"))
        .and_then(|v| v.get("universeId").and_then(|u| u.as_u64()))
    else {
        return (None, None, None);
    };
    let (mut name, mut creator) = (None, None);
    if let Some(v) = get_json(&format!("https://games.roblox.com/v1/games?universeIds={universe}")) {
        if let Some(g) = v.get("data").and_then(|d| d.get(0)) {
            name = g.get("name").and_then(|s| s.as_str()).map(str::to_string);
            creator = g.pointer("/creator/name").and_then(|s| s.as_str()).map(str::to_string);
        }
    }
    let mut thumb = None;
    if let Some(v) = get_json(&format!(
        "https://thumbnails.roblox.com/v1/games/icons?universeIds={universe}&size=256x256&format=Png&isCircular=false"
    )) {
        if let Some(url) = v.pointer("/data/0/imageUrl").and_then(|s| s.as_str()) {
            if let Ok(mut resp) = agent.get(url).call() {
                if let Ok(bytes) = resp.body_mut().with_config().limit(4 << 20).read_to_vec() {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        let img = img.thumbnail(256, 256).to_rgba8();
                        thumb = Some((img.width() as usize, img.height() as usize, img.into_raw()));
                    }
                }
            }
        }
    }
    (name, creator, thumb)
}

fn load_from_path(path: &Path, stage: &AtomicU8, place_id: Option<u64>, from_cache: bool, title: Option<String>, creator: Option<String>, thumb: Option<(usize, usize, Vec<u8>)>) -> Result<Loaded, String> {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > Document::MAX_MODEL_BYTES {
            return Err(fill(
                tr("{} is {} MB; the limit on this device is {} MB. Nothing was changed."),
                &[
                    &path.display().to_string(),
                    &(meta.len() >> 20).to_string(),
                    &(Document::MAX_MODEL_BYTES >> 20).to_string(),
                ],
            ));
        }
    }
    stage.store(1, Ordering::Relaxed);
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    stage.store(2, Ordering::Relaxed);
    let place = looks_like_place(path, &bytes);
    let dom = decode_source(&bytes, place).map_err(|e| fill(tr("Could not read the Roblox file: {}"), &[&e]))?;
    stage.store(3, Ordering::Relaxed);
    let tree = flatten(&dom);
    drop(dom);
    if tree.nodes.is_empty() {
        return Err(tr("The file has no objects to copy.").to_string());
    }
    let title = title.unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or("Map").to_string());
    Ok(Loaded {
        title,
        creator: creator.unwrap_or_default(),
        place_id,
        path: path.to_path_buf(),
        from_cache,
        bytes: bytes.len() as u64,
        tree,
        thumb,
    })
}

// ------------------------------------------------------------------ import

fn has_prop(class: &str, prop: &str) -> bool {
    let db = rbx_reflection_database::get().unwrap_or_else(|_| rbx_reflection_database::get_bundled());
    let mut cur = class;
    while let Some(c) = db.classes.get(cur) {
        if c.properties.contains_key(prop) {
            return true;
        }
        match &c.superclass {
            Some(s) => cur = s.as_ref(),
            None => break,
        }
    }
    false
}

const TERRAIN_PROPS: &[&str] = &[
    "SmoothGrid",
    "PhysicsGrid",
    "MaterialColors",
    "Decoration",
    "WaterColor",
    "WaterReflectance",
    "WaterTransparency",
    "WaterWaveSize",
    "WaterWaveSpeed",
];

fn classify_asset(report: &mut Report, v: &str) {
    let v = v.trim();
    if v.is_empty() {
        return;
    }
    let low = v.to_ascii_lowercase();
    if low.starts_with("rbxassetid://") || low.contains("/asset/?id=") || low.contains("/asset?id=") || low.starts_with("http") {
        report.assets_roblox += 1;
    } else if low.starts_with("rbxasset://") || low.starts_with("rbxthumb://") {
        report.assets_builtin += 1;
    } else if low.starts_with("file://") || low.contains(":\\") || low.starts_with('/') || low.starts_with("rbxgameasset://") {
        if report.assets_local.len() < 20 {
            report.assets_local.push(v.chars().take(80).collect());
        }
    }
}

/// Decodes the source again, keeps only what is ticked (and the folders that
/// hold it), and sorts out terrain and scripts. Runs on a worker thread.
fn prepare(path: &Path, place: bool, bits: Vec<bool>, ends: Vec<u32>, depth0_service: Vec<bool>, disable_scripts: bool, stage: &AtomicU8) -> Result<Prepared, String> {
    stage.store(0, Ordering::Relaxed);
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    stage.store(1, Ordering::Relaxed);
    let mut dom = decode_source(&bytes, place).map_err(|e| fill(tr("Could not read the Roblox file: {}"), &[&e]))?;
    drop(bytes);
    stage.store(2, Ordering::Relaxed);
    let order = preorder(&dom);
    let n = order.len();
    if n != bits.len() {
        return Err(tr("The source file changed since it was loaded. Load it again.").to_string());
    }
    let mut prefix = vec![0u32; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + bits[i] as u32;
    }
    let retained = |i: usize| bits[i] || prefix[ends[i] as usize] - prefix[i + 1] > 0;

    // Terrain: its data goes to the open place's Terrain, never pasted as an object.
    let mut terrain: Option<Vec<(Ustr, Variant)>> = None;
    let mut terrain_nodes = Vec::new();
    for i in 0..n {
        let Some(inst) = dom.get_by_ref(order[i]) else { continue };
        if inst.class == "Terrain" && bits[i] {
            if terrain.is_none() {
                let mut props = Vec::new();
                for name in TERRAIN_PROPS {
                    if let Some(v) = inst.properties.get(&ustr(name)) {
                        props.push((ustr(name), v.clone()));
                    }
                }
                terrain = Some(props);
            }
            terrain_nodes.push(order[i]);
        }
    }

    // Drop everything that is not ticked and holds nothing ticked.
    let mut to_destroy = Vec::new();
    let mut i = 0;
    while i < n {
        if !retained(i) {
            to_destroy.push(order[i]);
            i = ends[i] as usize;
        } else {
            i += 1;
        }
    }
    for r in to_destroy {
        dom.destroy(r);
    }
    for r in terrain_nodes {
        if dom.get_by_ref(r).is_some() {
            dom.destroy(r);
        }
    }
    // A service that is only there for its ticked children brings none of
    // its own settings (Lighting, Workspace gravity …).
    for i in 0..n {
        if depth0_service[i] && !bits[i] {
            if let Some(inst) = dom.get_by_ref_mut(order[i]) {
                inst.properties.clear();
            }
        }
    }
    stage.store(3, Ordering::Relaxed);

    // Scripts are inert on import; optionally also disabled so they do not
    // start the first time the place is played.
    let mut report = Report::default();
    let use_enabled = has_prop("Script", "Enabled");
    let use_disabled = has_prop("Script", "Disabled");
    let all: Vec<Ref> = dom
        .descendants_of(dom.root_ref())
        .map(|i| i.referent())
        .filter(|r| *r != dom.root_ref())
        .collect();
    for r in all {
        let Some(inst) = dom.get_by_ref_mut(r) else { continue };
        let class = inst.class.as_str().to_string();
        let st = &mut report.stats;
        st.total += 1;
        if class == "MeshPart" {
            st.mesh_parts += 1;
        } else if matches!(class.as_str(), "UnionOperation" | "NegateOperation") {
            st.unions += 1;
        } else if class != "Terrain" && doc::is_a(&class, "BasePart") {
            st.parts += 1;
        }
        if class == "Model" {
            st.models += 1;
        }
        if class == "Sound" {
            st.sounds += 1;
        }
        if matches!(class.as_str(), "ScreenGui" | "SurfaceGui" | "BillboardGui") {
            st.guis += 1;
        }
        if is_script_class(&class) {
            st.scripts += 1;
            if disable_scripts && class != "ModuleScript" {
                if use_enabled {
                    inst.properties.insert(ustr("Enabled"), Variant::Bool(false));
                }
                if use_disabled {
                    inst.properties.insert(ustr("Disabled"), Variant::Bool(true));
                }
                report.scripts_disabled += 1;
            }
        }
        for (k, v) in inst.properties.iter() {
            let key = k.as_str();
            let looks_asset = key.ends_with("Id") || key.ends_with("ID") || key == "Image" || key == "Texture" || key == "SoundId" || key == "MeshId" || key.starts_with("Color") && key.ends_with("Map");
            match v {
                Variant::Content(c) => {
                    if let Some(u) = c.as_uri() {
                        classify_asset(&mut report, u);
                    }
                }
                Variant::ContentId(c) => classify_asset(&mut report, c.as_str()),
                Variant::String(s) if looks_asset && (s.contains("://") || s.starts_with("rbx")) => classify_asset(&mut report, s),
                _ => {}
            }
        }
    }
    report.stats.terrain = terrain.is_some();
    Ok(Prepared { dom, terrain, report })
}

/// Puts prepared objects into `doc`: terrain first, then everything else as
/// one undo step. Returns what really arrived (counted from the document, not
/// from the source), notes for the person, and the new top-level objects.
fn apply_to_doc(doc: &mut Document, prepared: Prepared, replace: bool) -> (Report, Vec<String>, Vec<Ref>) {
    let Prepared { mut dom, terrain, mut report } = prepared;
    let mut details: Vec<String> = Vec::new();
    doc.ensure_services();

        if let Some(props) = terrain {
            let target = doc.workspace().and_then(|w| doc.find_child(w, "Terrain"));
            match target {
                Some(t) => {
                    let had = doc
                        .dom
                        .get_by_ref(t)
                        .and_then(|i| i.properties.get(&ustr("SmoothGrid")))
                        .is_some_and(|v| matches!(v, Variant::BinaryString(b) if AsRef::<[u8]>::as_ref(b).len() > 8));
                    let has_new = props.iter().any(|(k, v)| k.as_str() == "SmoothGrid" && matches!(v, Variant::BinaryString(b) if AsRef::<[u8]>::as_ref(b).len() > 8));
                    if !has_new {
                        details.push(tr("The source has no terrain voxels.").to_string());
                    } else if had && !replace {
                        report.terrain_skipped = true;
                    } else {
                        let edits = props.into_iter().map(|(k, v)| (t, k, v)).collect();
                        doc.set_props("Map Copier: terrain", edits, None);
                        report.terrain_applied = true;
                    }
                }
                None => details.push(tr("The open place has no Terrain object to receive the terrain.").to_string()),
            }
        }

        // Names that would clash with what is already in the target service.
        let doc_root = doc.dom.root_ref();
        let roots: Vec<Ref> = dom.root().children().to_vec();
        let has_service = roots.iter().any(|r| dom.get_by_ref(*r).is_some_and(|i| doc::is_service(i.class.as_str())));
        if has_service {
            for &svc in &roots {
                let Some(cls) = dom.get_by_ref(svc).map(|i| i.class.as_str().to_string()) else { continue };
                if cls == "Lighting" || !doc::is_service(&cls) {
                    continue;
                }
                let Some(target) = doc.find_child(doc_root, &cls) else { continue };
                let mut taken: HashSet<String> = doc
                    .dom
                    .get_by_ref(target)
                    .map(|t| t.children().iter().filter_map(|c| doc.dom.get_by_ref(*c).map(|i| i.name.clone())).collect())
                    .unwrap_or_default();
                let kids: Vec<Ref> = dom.get_by_ref(svc).map(|i| i.children().to_vec()).unwrap_or_default();
                for k in kids {
                    let Some(inst) = dom.get_by_ref_mut(k) else { continue };
                    let base = inst.name.clone();
                    if taken.contains(&base) && inst.class != "Camera" {
                        let mut n = 2;
                        let mut cand = format!("{base} ({n})");
                        while taken.contains(&cand) {
                            n += 1;
                            cand = format!("{base} ({n})");
                        }
                        inst.name = cand;
                        report.renamed += 1;
                    }
                    taken.insert(inst.name.clone());
                }
            }
        }

        let (groups, empty) = if has_service {
            (vec![(roots, doc_root)], false)
        } else {
            let parent = doc.default_parent();
            let empty = roots.is_empty();
            (vec![(roots, parent)], empty)
        };
        let mut inserted: Vec<Ref> = Vec::new();
        if !empty && dom.root().children().iter().any(|_| true) {
            // Only count a service whose children were really there.
            let before = doc.dom.descendants_of(doc.dom.root_ref()).count();
            inserted = doc.paste_dom_groups(dom, groups, "Map Copier");
            let after = doc.dom.descendants_of(doc.dom.root_ref()).count();
            report.inserted_roots = inserted.len();
            report.stats.total = after.saturating_sub(before);
        }
    (report, details, inserted)
}

impl Editor {
    fn map_copier_start_job(&mut self, kind: JobKind, label: String, stages: u8, f: impl FnOnce(Arc<AtomicU8>) -> JobResult + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let stage = Arc::new(AtomicU8::new(0));
        let st = stage.clone();
        let res = std::thread::Builder::new()
            .name("map-copier".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(st)));
                let _ = tx.send(out.unwrap_or_else(|_| {
                    JobResult::Loaded(Box::new(Err(tr("The reader stopped unexpectedly; nothing was changed.").to_string())))
                }));
            });
        if res.is_err() {
            self.ui.map_copier.error = Some(tr("Could not start the reader.").to_string());
            return;
        }
        self.ui.map_copier.job = Some(Job { kind, rx, stage, started: Instant::now(), label, stages });
    }

    /// Loads a place or model file as the source.
    pub fn map_copier_load_file(&mut self, path: PathBuf) {
        if self.ui.map_copier.job.is_some() {
            return;
        }
        self.ui.map_copier.open = true;
        self.ui.map_copier.error = None;
        self.ui.map_copier.notice = None;
        let label = path.file_name().and_then(|s| s.to_str()).unwrap_or("file").to_string();
        self.ui.map_copier.log_line(format!("Reading file {label}"));
        self.map_copier_start_job(JobKind::Load, label, 4, move |stage| {
            JobResult::Loaded(Box::new(load_from_path(&path, &stage, None, false, None, None, None)))
        });
    }

    /// Loads a place by ID or game link with the signed-in account.
    pub fn map_copier_load_place(&mut self) {
        if self.ui.map_copier.job.is_some() {
            return;
        }
        let input = self.ui.map_copier.input.clone();
        self.ui.map_copier.error = None;
        self.ui.map_copier.notice = None;
        let place = match rustudio_account::parse_place_ref(&input) {
            Ok(p) => p.place_id,
            Err(e) => {
                self.ui.map_copier.log_line(format!("ERROR: {e}"));
                self.ui.map_copier.error = Some(e);
                return;
            }
        };
        self.ui.map_copier.log_line(format!("Asking Roblox for place {place} with your account…"));
        let session = self
            .game
            .account
            .shared_client()
            .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|a| a.session.downloader())));
        let Some(session) = session else {
            let msg = tr("Sign in to your Roblox account first (Account menu): a place can only be downloaded with an account that has access to it.").to_string();
            self.ui.map_copier.log_line(format!("ERROR: {msg}"));
            self.ui.map_copier.error = Some(msg);
            return;
        };
        self.map_copier_start_job(JobKind::Load, format!("Place {place}"), 4, move |stage| {
            let r = (|| {
                let api = rustudio_account::CloudApi::new(session, rustudio_account::Endpoints::default(), None);
                let bytes = api.download(place, None).map(|(b, _)| b).map_err(|e| explain_download(place, &e.to_string()))?;
                if bytes.len() as u64 > Document::MAX_MODEL_BYTES {
                    return Err(fill(
                        tr("Place {} is {} MB; the limit on this device is {} MB. Nothing was changed."),
                        &[&place.to_string(), &(bytes.len() >> 20).to_string(), &(Document::MAX_MODEL_BYTES >> 20).to_string()],
                    ));
                }
                if bytes.is_empty() {
                    return Err(fill(tr("Roblox returned an empty file for place {}."), &[&place.to_string()]));
                }
                let dir = cache_dir();
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let path = dir.join(format!("place-{place}.rbxl"));
                std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
                let (name, creator, thumb) = place_details(place);
                load_from_path(&path, &stage, Some(place), true, name, creator, thumb)
            })();
            JobResult::Loaded(Box::new(r))
        });
    }

    pub(crate) fn map_copier_begin_import(&mut self) {
        self.map_copier_start_import();
    }

    fn map_copier_start_import(&mut self) {
        let mc = &mut self.ui.map_copier;
        let Some(src) = mc.source.as_ref() else { return };
        if src.selected() == 0 {
            mc.error = Some(tr("Tick at least one object first.").to_string());
            return;
        }
        if self.game.doc.kind != DocKind::Place {
            mc.error = Some(tr("Open or create a place first: Map Copier imports into the place that is open.").to_string());
            return;
        }
        let path = src.path.clone();
        let bits = src.checked.clone();
        let ends: Vec<u32> = src.tree.nodes.iter().map(|n| n.end).collect();
        let svc: Vec<bool> = src.tree.nodes.iter().map(|n| n.depth == 0 && doc::is_service(&n.class)).collect();
        let place = src.tree.is_place;
        let disable = mc.disable_scripts;
        mc.error = None;
        mc.notice = None;
        let label = src.title.clone();
        let count = src.selected();
        mc.log_line(format!("Importing {count} objects from \"{label}\"…"));
        self.map_copier_start_job(JobKind::Import, label, 4, move |stage| {
            JobResult::Prepared(Box::new(prepare(&path, place, bits, ends, svc, disable, &stage)))
        });
    }

    /// Moves the prepared objects into the open place: terrain first, then
    /// everything else as one undo step. Reports what really arrived.
    fn map_copier_apply(&mut self, prepared: Prepared) {
        let replace = self.ui.map_copier.replace_terrain;
        let (report, mut details, inserted) = apply_to_doc(&mut self.game.doc, prepared, replace);
        if !inserted.is_empty() {
            let valid: Vec<Ref> = inserted.iter().copied().filter(|r| self.game.doc.exists(*r)).collect();
            self.game.doc.selection = valid;
        }
        let landed = report.stats.total;


        let ok = landed > 0 || report.terrain_applied;
        if report.terrain_skipped {
            details.push(tr("Terrain skipped: the open place already has terrain. Tick \"Replace existing terrain\" to overwrite it.").to_string());
        }
        if ok {
            if landed > 0 {
                details.push(fill(
                    tr("{} objects entered the open place ({} parts, {} meshes, {} unions, {} models, {} scripts)."),
                    &[
                        &landed.to_string(),
                        &report.stats.parts.to_string(),
                        &report.stats.mesh_parts.to_string(),
                        &report.stats.unions.to_string(),
                        &report.stats.models.to_string(),
                        &report.stats.scripts.to_string(),
                    ],
                ));
            }
            if report.terrain_applied {
                details.push(tr("Terrain copied (undo it separately with Ctrl+Z).").to_string());
            }
            if report.renamed > 0 {
                details.push(fill(tr("{} objects were renamed \"Name (2)\" because the name already existed."), &[&report.renamed.to_string()]));
            }
            if report.stats.scripts > 0 {
                details.push(if report.scripts_disabled > 0 {
                    fill(tr("{} scripts were imported disabled and have not run. Read them before enabling."), &[&report.scripts_disabled.to_string()])
                } else {
                    tr("Scripts were imported as they are. They only run when you press Play.").to_string()
                });
            }
            if report.assets_roblox + report.assets_builtin > 0 {
            details.push(fill(
                tr("Asset references kept: {} Roblox assets, {} built-in. Whether each asset loads is up to Roblox and the owner's permissions; this app does not check them."),
                &[&report.assets_roblox.to_string(), &report.assets_builtin.to_string()],
            ));
            }
            if !report.assets_local.is_empty() {
                details.push(fill(
                    tr("{} references point to files on the author's computer and cannot load here, for example: {}"),
                    &[&report.assets_local.len().to_string(), &report.assets_local[0]],
                ));
            }
        } else if !report.terrain_skipped {
            details.push(tr("No object was added, so nothing changed.").to_string());
        }
        let headline = if ok {
            tr("Map copied into your project").to_string()
        } else if report.terrain_skipped {
            tr("Nothing copied").to_string()
        } else {
            tr("Map copy failed").to_string()
        };
        if ok {
            self.info(format!("Map Copier: {landed} objects imported."));
        } else {
            self.warn("Map Copier: nothing was imported.");
        }
        self.ui.map_copier.log_line(format!("{}: {}", if ok { "OK" } else { "FAILED" }, headline));
        for d in &details {
            self.ui.map_copier.log_line(format!("  {d}"));
        }
        self.ui.map_copier.notice = Some((ok, headline, details));
    }

    fn poll_map_copier(&mut self, ctx: &egui::Context) {
        let Some(job) = self.ui.map_copier.job.as_ref() else { return };
        let res = match job.rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.ui.map_copier.job = None;
                self.ui.map_copier.error = Some(tr("The reader stopped unexpectedly; nothing was changed.").to_string());
                return;
            }
        };
        self.ui.map_copier.job = None;
        match res {
            JobResult::Loaded(r) => match *r {
                Ok(l) => {
                    let mode = self.ui.map_copier.mode;
                    let mut s = Source::new(l, ctx);
                    s.apply_mode(mode);
                    self.ui.map_copier.log_line(format!(
                        "Loaded \"{}\": {} objects, {} MB ({})",
                        s.title,
                        s.tree.stats.total,
                        (s.bytes >> 20).max(1),
                        if s.tree.is_place { "place" } else { "model" }
                    ));
                    self.ui.map_copier.source = Some(s);
                }
                Err(e) => {
                    self.ui.map_copier.log_line(format!("ERROR: {e}"));
                    self.ui.map_copier.error = Some(e);
                }
            },
            JobResult::Prepared(r) => match *r {
                Ok(p) => self.map_copier_apply(p),
                Err(e) => {
                    self.ui.map_copier.log_line(format!("ERROR: {e}"));
                    self.ui.map_copier.notice = Some((false, tr("Map copy failed").to_string(), vec![e]));
                }
            },
        }
    }

    /// The Map Copier window.
    pub fn map_copier_window(&mut self, ctx: &egui::Context) {
        self.poll_map_copier(ctx);
        if self.ui.map_copier.importing_next {
            self.ui.map_copier.importing_next = false;
            self.map_copier_start_import();
        }
        if !self.ui.map_copier.open {
            return;
        }
        let pal = theme::current();
        let mut open = true;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 16.0).clamp(220.0, 440.0);
        let max_h = (screen.height() - 64.0).clamp(200.0, 640.0);
        let busy = self.ui.map_copier.job.is_some();
        let mut do_load_place = false;
        let mut do_pick_file = false;
        let mut do_import = false;
        let mut do_cancel = false;
        let mut do_clear = false;
        let mut new_mode: Option<Mode> = None;
        let has_terrain_target = self
            .game
            .doc
            .workspace()
            .and_then(|w| self.game.doc.find_child(w, "Terrain"))
            .and_then(|t| self.game.doc.dom.get_by_ref(t))
            .and_then(|i| i.properties.get(&ustr("SmoothGrid")))
            .is_some_and(|v| matches!(v, Variant::BinaryString(b) if AsRef::<[u8]>::as_ref(b).len() > 8));

        let signed_in = self
            .game
            .account
            .shared_client()
            .is_some_and(|c| c.lock().ok().is_some_and(|g| g.is_some()));
        let mc = &mut self.ui.map_copier;
        egui::Window::new(tr("Map Copier"))
            .id(egui::Id::new("map_copier_window"))
            .order(egui::Order::Foreground)
            .constrain_to(screen)
            .collapsible(false)
            .open(&mut open)
            .resizable(true)
            .default_width(max_w.min(400.0))
            .max_width(max_w)
            .max_height(max_h)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(tr("Copy a map you own, or one whose owner gave you the file or edit access, into the open project. Places are downloaded with your signed-in account and only if Roblox allows it."))
                        .small()
                        .color(pal.text_muted),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 78.0).max(100.0);
                    let r = ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut mc.input)
                            .hint_text(tr("Place ID or game link"))
                            .desired_width(w),
                    );
                    let go = ui.add_enabled(!busy && !mc.input.trim().is_empty(), egui::Button::new(tr("Load"))).clicked()
                        || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !busy);
                    if go {
                        do_load_place = true;
                    }
                });
                ui.label(
                    RichText::new(if signed_in {
                        tr("Roblox account: signed in (Place IDs can be loaded)")
                    } else {
                        tr("Roblox account: not signed in (Place IDs need sign-in; files work without)")
                    })
                    .small()
                    .color(if signed_in { pal.success } else { pal.warning }),
                );
                ui.horizontal(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new(tr("Import File (.rbxl .rbxlx .rbxm)"))).clicked() {
                        do_pick_file = true;
                    }
                    if mc.source.is_some() && ui.add_enabled(!busy, egui::Button::new(tr("Close source"))).clicked() {
                        do_clear = true;
                    }
                });

                if let Some(job) = &mc.job {
                    ui.add_space(6.0);
                    let stage = job.stage.load(Ordering::Relaxed).min(job.stages - 1);
                    let names: [&str; 4] = match job.kind {
                        JobKind::Load => ["Downloading", "Reading file", "Parsing objects", "Building the list"],
                        JobKind::Import => ["Opening source", "Reading file", "Parsing objects", "Selecting what to copy"],
                    };
                    let frac = (stage as f32 + 0.5) / job.stages as f32;
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .show_percentage()
                            .text(format!("{} · {}", tr(names[stage as usize]), job.label)),
                    );
                    ui.label(
                        RichText::new(format!("{:.0} s", job.started.elapsed().as_secs_f32()))
                            .small()
                            .color(pal.text_muted),
                    );
                    if ui.button(tr("Cancel")).clicked() {
                        do_cancel = true;
                    }
                }

                if let Some(e) = &mc.error {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 28))
                        .corner_radius(6.0)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.label(RichText::new(e).small().color(pal.danger));
                        });
                }
                if let Some((ok, head, details)) = &mc.notice {
                    ui.add_space(6.0);
                    let c = if *ok { pal.success } else { pal.danger };
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 28))
                        .corner_radius(6.0)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.label(RichText::new(head).strong().color(c));
                            for d in details {
                                ui.label(RichText::new(d).small().color(pal.text));
                            }
                        });
                }

                if let Some(src) = mc.source.as_mut() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if let Some(t) = &src.thumb {
                            ui.add(egui::Image::new((t.id(), egui::vec2(72.0, 72.0))).corner_radius(6.0));
                        }
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&src.title).strong().size(15.0).color(pal.text));
                            if !src.creator.is_empty() {
                                ui.label(RichText::new(format!("{} {}", tr("by"), src.creator)).small().color(pal.text_muted));
                            }
                            if let Some(p) = src.place_id {
                                ui.label(RichText::new(format!("Place ID {p}")).small().color(pal.text_muted));
                            }
                            let s = &src.tree.stats;
                            ui.label(
                                RichText::new(format!(
                                    "{} {} · {} MB · {}",
                                    s.total,
                                    tr("objects"),
                                    (src.bytes >> 20).max(1),
                                    if src.tree.is_place { tr("place file") } else { tr("model file") }
                                ))
                                .small()
                                .color(pal.text_muted),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} parts · {} mesh · {} union · {} scripts{}",
                                    s.parts,
                                    s.mesh_parts,
                                    s.unions,
                                    s.scripts,
                                    if s.terrain { " · terrain" } else { "" }
                                ))
                                .small()
                                .color(pal.text_muted),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        for m in Mode::ALL {
                            if ui.selectable_label(mc.mode == m, tr(m.label())).clicked() {
                                new_mode = Some(m);
                            }
                        }
                    });
                    ui.label(RichText::new(tr(mc.mode.hint())).small().color(pal.text_muted));
                    ui.horizontal(|ui| {
                        if ui.small_button(tr("Select All")).clicked() {
                            src.set_all(true);
                        }
                        if ui.small_button(tr("Clear")).clicked() {
                            src.set_all(false);
                        }
                        ui.label(
                            RichText::new(format!("{} / {}", src.selected(), src.tree.nodes.len()))
                                .small()
                                .color(pal.text_muted),
                        );
                    });

                    if src.vis_dirty {
                        src.rebuild_visible();
                    }
                    let rows = src.visible.len();
                    let row_h = 22.0;
                    egui::Frame::new()
                        .fill(pal.input_bg)
                        .corner_radius(6.0)
                        .inner_margin(4.0)
                        .show(ui, |ui| {
                            egui::ScrollArea::both()
                                .id_salt("map_copier_tree")
                                .max_height(260.0)
                                .auto_shrink([false, false])
                                .show_rows(ui, row_h, rows, |ui, range| {
                                    for ri in range {
                                        let i = src.visible[ri] as usize;
                                        let (class, name, depth, end) = {
                                            let n = &src.tree.nodes[i];
                                            (n.class.clone(), n.name.clone(), n.depth, n.end as usize)
                                        };
                                        let (c, t) = src.count(i);
                                        let has_kids = end > i + 1;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 2.0;
                                            ui.add_space(depth as f32 * 14.0);
                                            if has_kids {
                                                let open = src.expanded.contains(&(i as u32));
                                                if ui.add(egui::Button::new(if open { "v" } else { ">" }).frame(false).min_size(egui::vec2(18.0, 18.0))).clicked() {
                                                    if open {
                                                        src.expanded.remove(&(i as u32));
                                                    } else {
                                                        src.expanded.insert(i as u32);
                                                    }
                                                    src.vis_dirty = true;
                                                }
                                            } else {
                                                ui.add_space(20.0);
                                            }
                                            let mut on = c == t;
                                            let mixed = c > 0 && c < t;
                                            let resp = if mixed {
                                                let mut m = true;
                                                ui.add(egui::Checkbox::new(&mut m, "").indeterminate(true))
                                            } else {
                                                ui.checkbox(&mut on, "")
                                            };
                                            if resp.clicked() {
                                                src.toggle(i);
                                            }
                                            ui.label(RichText::new(&name).color(pal.text));
                                            ui.label(RichText::new(&class).small().color(pal.text_dim));
                                        });
                                    }
                                });
                        });

                    ui.add_space(6.0);
                    ui.checkbox(&mut mc.disable_scripts, tr("Import scripts disabled (safer, review before enabling)"));
                    if has_terrain_target && src.tree.stats.terrain {
                        ui.checkbox(&mut mc.replace_terrain, tr("Replace existing terrain"));
                    }
                    ui.add_space(4.0);
                    let n = src.selected();
                    let label = format!("{}  ({} {})", tr("Import into project"), n, tr("objects"));
                    let btn = egui::Button::new(RichText::new(label).strong().color(pal.text_on_accent))
                        .fill(pal.accent)
                        .min_size(egui::vec2(ui.available_width(), 34.0));
                    if ui.add_enabled(!busy && n > 0, btn).clicked() {
                        do_import = true;
                    }
                }
                if !mc.log.is_empty() {
                    ui.add_space(6.0);
                    egui::CollapsingHeader::new(RichText::new(tr("Log")).small().color(pal.text_muted))
                        .default_open(true)
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical().id_salt("map_copier_log").max_height(90.0).stick_to_bottom(true).show(ui, |ui| {
                                for l in &mc.log {
                                    let c = if l.starts_with("ERROR") || l.starts_with("FAILED") { pal.danger } else { pal.text_dim };
                                    ui.label(RichText::new(l).monospace().size(10.5).color(c));
                                }
                            });
                        });
                }
            });
        if !open {
            mc.open = false;
        }
        if let Some(m) = new_mode {
            mc.mode = m;
            if let Some(s) = mc.source.as_mut() {
                s.apply_mode(m);
            }
        }
        if do_clear {
            self.map_copier_clear();
        }
        if do_cancel {
            // The worker finishes on its own; its result is dropped.
            self.ui.map_copier.job = None;
        }
        if do_load_place {
            self.map_copier_load_place();
        }
        if do_pick_file {
            use crate::file_dialog::{Kind, Purpose, Request};
            let d = Request::new()
                .set_title("Map Copier: choose a place or model file")
                .add_filter("Roblox place & model files", &["rbxl", "rbxlx", "rbxm", "rbxmx"]);
            self.dialogs.start(Purpose::MapCopierFile, d, Kind::PickFile);
        }
        if do_import {
            // One frame later so the progress bar shows before the work starts.
            self.ui.map_copier.importing_next = true;
            ctx.request_repaint();
        }
    }

    fn map_copier_clear(&mut self) {
        let mc = &mut self.ui.map_copier;
        if let Some(s) = mc.source.take() {
            if s.from_cache {
                let _ = std::fs::remove_file(&s.path);
            }
        }
        mc.notice = None;
        mc.error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn sample() -> WeakDom {
        let ws = InstanceBuilder::new("Workspace")
            .with_child(InstanceBuilder::new("Terrain"))
            .with_child(InstanceBuilder::new("Camera"))
            .with_child(
                InstanceBuilder::new("Model")
                    .with_name("House")
                    .with_child(InstanceBuilder::new("Part").with_name("Wall"))
                    .with_child(InstanceBuilder::new("Script").with_name("Door")),
            )
            .with_child(InstanceBuilder::new("Folder").with_name("Trees").with_child(InstanceBuilder::new("MeshPart")));
        let ss = InstanceBuilder::new("ServerScriptService").with_child(InstanceBuilder::new("Script").with_name("Main"));
        WeakDom::new(InstanceBuilder::new("DataModel").with_child(ws).with_child(ss))
    }

    fn loaded(dom: &WeakDom) -> Source {
        let tree = flatten(dom);
        let n = tree.nodes.len();
        let ctx = egui::Context::default();
        let l = Loaded {
            title: "t".into(),
            creator: String::new(),
            place_id: None,
            path: PathBuf::new(),
            from_cache: false,
            bytes: 1,
            tree,
            thumb: None,
        };
        let s = Source::new(l, &ctx);
        assert_eq!(s.checked.len(), n);
        s
    }

    #[test]
    fn flatten_keeps_order_nesting_and_counts() {
        let dom = sample();
        let t = flatten(&dom);
        let names: Vec<_> = t.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            names,
            ["Workspace", "Terrain", "Camera", "House", "Wall", "Door", "Trees", "MeshPart", "ServerScriptService", "Main"]
        );
        assert!(t.is_place);
        assert_eq!(t.nodes[0].end, 8);
        assert_eq!(t.nodes[3].end, 6);
        assert_eq!(t.stats.parts, 1);
        assert_eq!(t.stats.mesh_parts, 1);
        assert_eq!(t.stats.scripts, 2);
        assert!(t.stats.terrain);
        assert_eq!(preorder(&dom).len(), t.nodes.len());
    }

    #[test]
    fn modes_tick_the_right_things() {
        let dom = sample();
        let mut s = loaded(&dom);
        s.apply_mode(Mode::Map);
        let ticked: Vec<_> = s.tree.nodes.iter().zip(&s.checked).filter(|(_, c)| **c).map(|(n, _)| n.name.as_str()).collect();
        assert_eq!(ticked, ["House", "Wall", "Trees", "MeshPart"]);
        s.apply_mode(Mode::Script);
        let ticked: Vec<_> = s.tree.nodes.iter().zip(&s.checked).filter(|(_, c)| **c).map(|(n, _)| n.name.as_str()).collect();
        assert_eq!(ticked, ["Door", "Main"]);
        s.apply_mode(Mode::Terrain);
        assert_eq!(s.selected(), 1);
        s.apply_mode(Mode::Model);
        s.rebuild_visible();
        // Workspace (holds a Model) and House only.
        assert_eq!(s.visible.len(), 2);
    }

    #[test]
    fn toggling_a_parent_ticks_its_whole_subtree() {
        let dom = sample();
        let mut s = loaded(&dom);
        s.apply_mode(Mode::Selected);
        assert_eq!(s.selected(), 0);
        s.toggle(3);
        assert_eq!(s.selected(), 3);
        assert_eq!(s.count(0), (3, 8));
        s.toggle(3);
        assert_eq!(s.selected(), 0);
    }

    fn write_sample(dir: &Path) -> PathBuf {
        let dom = sample();
        let mut buf = Vec::new();
        rbx_binary::to_writer(&mut buf, &dom, dom.root().children()).unwrap();
        let p = dir.join("sample.rbxl");
        std::fs::write(&p, buf).unwrap();
        p
    }

    #[test]
    fn prepare_keeps_only_what_is_ticked_and_disables_scripts() {
        let dir = std::env::temp_dir().join("map_copier_test_a");
        std::fs::create_dir_all(&dir).unwrap();
        let path = write_sample(&dir);
        let dom = sample();
        let tree = flatten(&dom);
        let ends: Vec<u32> = tree.nodes.iter().map(|n| n.end).collect();
        let svc: Vec<bool> = tree.nodes.iter().map(|n| n.depth == 0 && doc::is_service(&n.class)).collect();
        // Tick only House and its children.
        let mut bits = vec![false; tree.nodes.len()];
        for b in &mut bits[3..6] {
            *b = true;
        }
        let stage = AtomicU8::new(0);
        let p = prepare(&path, true, bits, ends, svc, true, &stage).unwrap();
        // Workspace (shell) → House → Wall, Door; nothing else.
        assert_eq!(p.report.stats.total, 4);
        assert_eq!(p.report.stats.scripts, 1);
        assert_eq!(p.report.scripts_disabled, 1);
        assert!(p.terrain.is_none());
        let ws = p.dom.root().children()[0];
        assert_eq!(p.dom.get_by_ref(ws).unwrap().class, "Workspace");
        assert_eq!(p.dom.root().children().len(), 1);
    }

    #[test]
    fn place_ids_and_links_parse_and_refusals_are_explained() {
        assert_eq!(rustudio_account::parse_place_ref("https://www.roblox.com/games/123456/Island").unwrap().place_id, 123456);
        assert!(rustudio_account::parse_place_ref("not a place").is_err());
        assert!(explain_download(7, "HTTP 403 Forbidden").contains("7"));
        assert!(explain_download(7, "status 404").contains("not found") || explain_download(7, "status 404").contains("7"));
    }

    fn tick(bits: &mut [bool], from: usize, to: usize) {
        for b in &mut bits[from..to] {
            *b = true;
        }
    }

    #[test]
    fn importing_into_a_place_is_real_merges_names_and_undoes_in_one_step() {
        let dir = std::env::temp_dir().join("map_copier_test_b");
        std::fs::create_dir_all(&dir).unwrap();
        let path = write_sample(&dir);
        let dom = sample();
        let tree = flatten(&dom);
        let ends: Vec<u32> = tree.nodes.iter().map(|n| n.end).collect();
        let svc: Vec<bool> = tree.nodes.iter().map(|n| n.depth == 0 && doc::is_service(&n.class)).collect();
        let stage = AtomicU8::new(0);

        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        // The user already has a "House": it must stay, the copy gets "House (2)".
        let mine = d.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Model").with_name("House"));
        let before = d.dom.descendants_of(d.dom.root_ref()).count();
        let undo_before = d.undo_len();

        // Copy the House and the Folder of trees (not Terrain, not scripts of other services).
        let mut bits = vec![false; tree.nodes.len()];
        tick(&mut bits, 3, 8);
        let p = prepare(&path, true, bits, ends.clone(), svc.clone(), false, &stage).unwrap();
        let (report, _notes, inserted) = apply_to_doc(&mut d, p, false);
        assert_eq!(inserted.len(), 2);
        assert_eq!(report.renamed, 1);
        assert_eq!(report.stats.total, 5, "House, Wall, Door, Trees, MeshPart");
        let after = d.dom.descendants_of(d.dom.root_ref()).count();
        assert_eq!(after - before, 5);
        assert!(d.exists(mine), "the user's own object is untouched");
        let names: Vec<String> = d.dom.get_by_ref(ws).unwrap().children().iter().map(|c| d.dom.get_by_ref(*c).unwrap().name.clone()).collect();
        assert!(names.contains(&"House".to_string()) && names.contains(&"House (2)".to_string()), "{names:?}");
        // Scripts came in, not run, and kept inside their model.
        assert_eq!(report.stats.scripts, 1);
        // One undo step takes the whole copy out again.
        assert_eq!(d.undo_len(), undo_before + 1);
        d.undo();
        assert_eq!(d.dom.descendants_of(d.dom.root_ref()).count(), before);
        assert!(d.exists(mine));
    }

    #[test]
    fn a_service_copied_whole_merges_into_the_open_place() {
        let dir = std::env::temp_dir().join("map_copier_test_c");
        std::fs::create_dir_all(&dir).unwrap();
        let path = write_sample(&dir);
        let dom = sample();
        let tree = flatten(&dom);
        let ends: Vec<u32> = tree.nodes.iter().map(|n| n.end).collect();
        let svc: Vec<bool> = tree.nodes.iter().map(|n| n.depth == 0 && doc::is_service(&n.class)).collect();
        let stage = AtomicU8::new(0);
        let mut d = Document::new_place();
        let bits = vec![true; tree.nodes.len()];
        let p = prepare(&path, true, bits, ends, svc, true, &stage).unwrap();
        let (report, _n, _i) = apply_to_doc(&mut d, p, false);
        assert_eq!(report.stats.total, 6, "services merge; Terrain and the default Camera are not duplicated: {report:?}");
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let main = d.dom.get_by_ref(sss).unwrap().children().iter().any(|c| d.dom.get_by_ref(*c).unwrap().name == "Main");
        assert!(main, "ServerScriptService content merged into the existing service");
        assert_eq!(report.scripts_disabled, 2);
    }

    #[test]
    fn terrain_is_copied_only_when_asked_if_the_place_has_terrain() {
        let mut src = sample();
        let ws = src.root().children()[0];
        let t = src.get_by_ref(src.get_by_ref(ws).unwrap().children()[0]).unwrap().referent();
        src.get_by_ref_mut(t).unwrap().properties.insert(ustr("SmoothGrid"), Variant::BinaryString(vec![1u8; 64].into()));
        let dir = std::env::temp_dir().join("map_copier_test_d");
        std::fs::create_dir_all(&dir).unwrap();
        let mut buf = Vec::new();
        rbx_binary::to_writer(&mut buf, &src, src.root().children()).unwrap();
        let path = dir.join("t.rbxl");
        std::fs::write(&path, buf).unwrap();
        let tree = flatten(&src);
        let ends: Vec<u32> = tree.nodes.iter().map(|n| n.end).collect();
        let svc: Vec<bool> = tree.nodes.iter().map(|n| n.depth == 0 && doc::is_service(&n.class)).collect();
        let stage = AtomicU8::new(0);
        let mut bits = vec![false; tree.nodes.len()];
        bits[1] = true; // Terrain
        let mut d = Document::new_place();
        let p = prepare(&path, true, bits.clone(), ends.clone(), svc.clone(), true, &stage).unwrap();
        assert!(p.terrain.is_some());
        let (rep, _n, ins) = apply_to_doc(&mut d, p, false);
        assert!(rep.terrain_applied && ins.is_empty());
        let wsd = d.workspace().unwrap();
        let tt = d.find_child(wsd, "Terrain").unwrap();
        let grid = d.dom.get_by_ref(tt).unwrap().properties.get(&ustr("SmoothGrid")).cloned();
        assert!(matches!(grid, Some(Variant::BinaryString(b)) if AsRef::<[u8]>::as_ref(&b).len() == 64));
        // A second copy onto existing terrain is skipped unless replacing is chosen.
        let p = prepare(&path, true, bits, ends, svc, true, &stage).unwrap();
        let (rep, _n, _i) = apply_to_doc(&mut d, p, false);
        assert!(rep.terrain_skipped && !rep.terrain_applied);
    }
}
