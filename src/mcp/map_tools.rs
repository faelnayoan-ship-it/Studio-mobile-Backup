//! The Map Builder tools: islands, mountains, lakes, rivers, roads, bridges
//! and a height map to check the result. Each tool is a handler in map.luau,
//! run in the edit DataModel through the same path as `run_luau`, so edits
//! are undoable and obey the same rules (not during Play, Team Create needs
//! the live group).

use serde_json::{json, Value as J};

use super::settings::Group;
use super::tools::ToolDef;

const LUAU: &str = include_str!("map.luau");

macro_rules! map_tool {
    ($name:literal, $write:literal, $desc:literal, $props:expr, $req:expr) => {
        ToolDef { name: $name, group: Group::Edit, write: $write, doc_write: $write, description: $desc, props: $props, required: $req }
    };
}

pub static TOOLS: &[ToolDef] = &[
    map_tool!("map_island", true,
        "Map Builder: builds an island of terrain: a rocky cone under the sea, a sand shelf and a grassy hill with lumps. `center` y is the sea level. With `ocean` it also fills a block of water around it. Look at the result with screenshot or map_height_map.",
        r#"{"center": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "radius": {"type": "number", "description": "Studs, default 120"}, "height": {"type": "number", "description": "Hill height above the sea, default 14"}, "depth": {"type": "number"}, "material": {"type": "string", "description": "Top material, default Grass"}, "beach": {"type": "string", "description": "Default Sand"}, "base_material": {"type": "string", "description": "Default Rock"}, "ocean": {"type": "boolean"}, "ocean_size": {"type": "number"}, "seed": {"type": "number", "description": "Changes the lumps"}}"#, &[]),
    map_tool!("map_mountain", true,
        "Map Builder: builds a mountain of terrain from `center` (its foot) up: grass at the bottom, rock, then a snow cap, with spurs around the foot.",
        r#"{"center": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "base_radius": {"type": "number", "description": "Default 150"}, "height": {"type": "number", "description": "Default 180"}, "material": {"type": "string", "description": "Default Rock"}, "base_material": {"type": "string", "description": "Default Grass"}, "snow": {"type": "boolean", "description": "Default true"}, "seed": {"type": "number"}}"#, &[]),
    map_tool!("map_lake", true,
        "Map Builder: carves a round lake into existing terrain at `center` (its y is the ground level there), lays a bed and fills it with water just under the surface.",
        r#"{"center": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "radius": {"type": "number", "description": "Default 60"}, "depth": {"type": "number", "description": "Default 14"}, "bed_material": {"type": "string", "description": "Default Sand"}}"#, &[]),
    map_tool!("map_river", true,
        "Map Builder: carves a river along a line of points into the terrain (each point's y is the ground level there) and fills it with water. Keep the points' y values falling or level so the water stays in the bed.",
        r#"{"points": {"type": "array", "minItems": 2, "items": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "description": "Points [x, y, z] in studs, in order"}, "width": {"type": "number", "description": "Default 24"}, "depth": {"type": "number", "description": "Default 10"}}"#, &["points"]),
    map_tool!("map_road", true,
        "Map Builder: lays a road of flat Parts along the points, in Workspace.Map. By default each point is dropped onto the terrain below it.",
        r#"{"points": {"type": "array", "minItems": 2, "items": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "description": "Points [x, y, z] in studs, in order"}, "width": {"type": "number", "description": "Default 14"}, "material": {"type": "string", "description": "Default Asphalt"}, "follow_terrain": {"type": "boolean", "description": "Default true"}, "name": {"type": "string"}}"#, &["points"]),
    map_tool!("map_bridge", true,
        "Map Builder: builds a bridge (deck, rails and pillars down to the ground) between two points, in Workspace.Map.",
        r#"{"from": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "to": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "width": {"type": "number", "description": "Default 14"}, "material": {"type": "string", "description": "Default Wood"}, "rail_height": {"type": "number", "description": "0 for no rails; default 3.5"}, "pillar_spacing": {"type": "number", "description": "Default 40"}, "name": {"type": "string"}}"#, &["from", "to"]),
    map_tool!("map_terrain_fill", true,
        "Map Builder: fills one shape of terrain: block, ball, cylinder or wedge, in any material (Air digs). The low-level brush the other map tools are made of.",
        r#"{"shape": {"enum": ["block", "ball", "cylinder", "wedge"]}, "material": {"type": "string"}, "position": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "size": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "description": "block / wedge"}, "radius": {"type": "number", "description": "ball / cylinder"}, "height": {"type": "number", "description": "cylinder"}}"#, &["shape"]),
    map_tool!("map_clear_terrain", true,
        "Map Builder: removes all terrain from the place (undoable).",
        "{}", &[]),
    ToolDef {
        name: "map_height_map",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Map Builder: samples the ground height on a grid with downward rays (false = nothing below), so an AI can check a map it built: a lake sits lower than its shore, a mountain rises where it should. Up to 40 x 40 samples; rows run along z, columns along x.",
        props: r#"{"center": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "size": {"type": "number", "description": "Side of the square in studs, default 200"}, "step": {"type": "number", "description": "Studs between samples"}}"#,
        required: &[],
    },
];

/// `run_luau` arguments that run one map tool.
pub fn luau_args(tool: &str, a: &J) -> Result<J, String> {
    let handler = match tool {
        "map_island" => "island",
        "map_mountain" => "mountain",
        "map_lake" => "lake",
        "map_river" => "river",
        "map_road" => "road",
        "map_bridge" => "bridge",
        "map_terrain_fill" => "fill",
        "map_clear_terrain" => "clear",
        "map_height_map" => "height_map",
        _ => return Err(format!("Unknown map tool {tool}")),
    };
    let json = serde_json::to_string(a).map_err(|e| e.to_string())?;
    let mut eq = String::from("=");
    while json.contains(&format!("]{eq}]")) {
        eq.push('=');
    }
    let code = format!("{LUAU}\nreturn Map.call({handler:?}, game:GetService(\"HttpService\"):JSONDecode([{eq}[{json}]{eq}]))\n");
    Ok(json!({ "code": code, "target": "edit", "timeout": 120.0 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_map_tool_has_a_handler_and_valid_schema() {
        for t in TOOLS {
            let a = json!({});
            let args = luau_args(t.name, &a).unwrap();
            assert!(args["code"].as_str().unwrap().contains("Map.call("));
            let props: J = serde_json::from_str(t.props).unwrap_or_else(|e| panic!("{}: {e}", t.name));
            for r in t.required {
                assert!(props.get(*r).is_some(), "{}: required {r} missing", t.name);
            }
        }
        assert!(luau_args("map_nope", &json!({})).is_err());
    }

    #[test]
    fn arguments_cannot_close_the_long_bracket() {
        let args = luau_args("map_road", &json!({"name": "a]=]b]==]c"})).unwrap();
        assert!(args["code"].as_str().unwrap().contains("[===["));
    }

    #[test]
    fn only_the_height_map_is_a_read() {
        for t in TOOLS {
            assert_eq!(t.group == Group::Read, t.name == "map_height_map");
            assert_eq!(t.write, t.name != "map_height_map");
        }
    }
}
