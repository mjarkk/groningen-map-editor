//! From the names of the map, which say nothing about any game, to those of BeamNG. What that wants to know and the map does not say, is
//! added here. `shared/src/tile.rs` of groningen-map-editor lists all kinds and fields that there can be; one that is not known here is an
//! error, so that nothing disappears from the level without anybody noticing.

use anyhow::{Context, Result, bail};
use serde_json::{Map as Json, Value, json};

use crate::store::{LEVEL, Object};

type Fields = Json<String, Value>;

const TOP: &str = "main/MissionGroup";
const STARTS: &str = "main/MissionGroup/PlayerDropPoints";
pub const START: &str = "SpawnSphere";
/// The titles of the starting locations, the default one first.
const TOLD: &str = include_str!("../data/spawn_points.json");

/// The game's own pictures of the three lights of a traffic light, and of the colours that its scripts switch them to.
const LENSES: &str = "/assets/materials/utility/trafficLight/instanced_trafficlight_lights.png";
const PALETTE: &str = "/assets/materials/utility/trafficLight/instanced_trafficlight_palette.color.png";

/// What the materials of a model ask of the object.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
pub enum Asks {
    #[default]
    Nothing,
    Glow,
    /// The lenses of a traffic light.
    Signal,
}

pub fn asks(material: &Fields) -> Asks {
    let on = |k: &str| material.get(k) == Some(&Value::Bool(true));
    // The pictures of a lens are the game's own, so the map has none for it.
    let is_lens = on("color_by_object") && !["color_map", "color_by_object_map"].iter().any(|k| material.contains_key(*k));
    match on("glow_by_object") {
        _ if is_lens => Asks::Signal,
        true => Asks::Glow,
        false => Asks::Nothing,
    }
}

fn fixed(v: Value) -> Fields {
    match v {
        Value::Object(o) => o,
        _ => Fields::new(),
    }
}

/// The class, and the fields that do not differ from one object to the next.
fn class(kind: &str) -> Option<(&'static str, Value)> {
    Some(match kind {
        "model" => ("TSStatic", json!({"decalType": "None", "useInstanceRenderData": true})),
        // Without `autoLanes: false` the game ignores the numbers of lanes.
        "road" => (
            "DecalRoad",
            json!({"material": "road_invisible", "autoLanes": false, "useSubdivisions": false, "improvedSpline": true, "overObjects": true}),
        ),
        "water" => (
            "WaterBlock",
            json!({
                "depthGradientMax": 3,
                "depthGradientTex": "/assets/materials/tileable/water/depthcolor_ramp/depthcolor_ramp_italy_muddy_b.png",
                "foamTex": "/assets/materials/tileable/water/water_effects/foam2_b.color.dds",
                "rippleTex": "/assets/materials/tileable/water/water_effects/ripple_nm.normal.dds",
                "fresnelBias": 0.04, "fresnelPower": 4, "fullReflect": false, "gridSize": 1, "specularPower": 120, "viscosity": 0.001,
                "waterFogDensity": 1.5, "waterFogDensityOffset": 0.2, "wetDarkening": 0.4, "wetDepth": 0.5
            }),
        ),
        "spot_light" => ("SpotLight", json!({})),
        "point_light" => ("PointLight", json!({})),
        "start" => (
            START,
            json!({"dataBlock": "SpawnSphereMarker", "radius": 1, "spawnClass": "player", "spawnDatablock": "DefaultPlayerData", "sphereWeight": "1"}),
        ),
        "group" => ("SimGroup", json!({"_no_position": true})),
        "sky" => (
            "ScatterSky",
            json!({
                "_no_position": true,
                "ambientScaleGradientFile": "art/sky_gradients/default/gradient_ambient.png",
                "colorizeGradientFile": "art/sky_gradients/default/gradient_colorize.png",
                "fogScaleGradientFile": "art/sky_gradients/default/gradient_fog.png",
                "nightFogGradientFile": "art/sky_gradients/default/gradient_fog.png",
                "nightGradientFile": "art/sky_gradients/default/gradient_ambient.png",
                "sunScaleGradientFile": "art/sky_gradients/default/gradient_sunscale.png",
                "flareScale": 5, "flareType": "BNG_Sunflare_3", "moonMat": "Moon_Glow_Mat", "nightCubemap": "nightCubemap", "texSize": 2048
            }),
        ),
        "sun" => ("TimeOfDay", json!({"_no_position": true, "dayScale": 1, "nightScale": 1.5, "play": false, "version": 2})),
        "fog" => (
            "LevelInfo",
            json!({"_no_position": true, "canvasClearColor": "black", "globalEnviromentMap": "BNG_Sky_02_cubemap", "gravity": -9.81}),
        ),
        "clouds" => (
            "CloudLayer",
            json!({
                "_no_position": true, "exposure": 0, "texture": "levels/Utah/art/skies/clouds_fluffy.dds",
                "Textures": [
                    {"texSpeed": 0.002},
                    {"texDirection": [0.8, 0.2], "texScale": 2, "texSpeed": 0.025},
                    {"texDirection": [0.2, 0.5], "texScale": 0.5, "texSpeed": 0.035}
                ]
            }),
        ),
        "plane" => ("GroundPlane", json!({})),
        _ => return None,
    })
}

/// A colour with how opaque it is.
fn with(colour: &Value, opaque: f64) -> Result<Value> {
    let mut all = colour.as_array().filter(|c| c.len() == 3).context("a colour is three numbers")?.clone();
    all.push(if opaque == 1.0 { json!(1) } else { json!(opaque) });
    Ok(all.into())
}

fn bytes(colour: &Value) -> Result<Vec<u8>> {
    let all = colour.as_array().filter(|c| c.len() == 3).context("a colour is three numbers")?;
    Ok(all.iter().map(|v| (v.as_f64().unwrap_or(0.0) * 255.0).round() as u8).collect())
}

/// The class and the fields of an object. `asks` is the most that a material of its model asks for.
pub fn object(kind: &str, own: Fields, asks: Asks) -> Result<(&'static str, Fields)> {
    let (class, more) = class(kind).with_context(|| format!("this program does not know the kind {kind:?}"))?;
    let mut new = fixed(more);
    if kind == "model" {
        // Without a colour of its own the game shows such a material as lit, by day too.
        if asks != Asks::Nothing || own.contains_key("night_glow") {
            new.insert("instanceColor".into(), json!([0, 0, 0, 1]));
        }
        if asks == Asks::Signal || own.contains_key("signal") {
            new.extend(fixed(json!({
                "annotation": "TRAFFIC_SIGNALS", "dynamic": "1", "useInstanceRenderData": false,
                "instanceColor": [0, 0, 0, 1], "instanceColor1": [0, 0, 0, 1], "instanceColor2": [0, 0, 0, 1]
            })));
        }
    }
    let mut put = |name: &str, v: Value| drop(new.insert(name.into(), v));
    for (key, v) in own {
        match (kind, key.as_str()) {
            (_, "key") => put("persistentId", v),

            ("model", "collision") => put(
                "collisionType",
                match v.as_str() {
                    Some("none") => "None".into(),
                    Some("simple") => "Collision Mesh".into(),
                    Some("mesh") => "Visible Mesh Final".into(),
                    _ => bail!("this program does not know the collision {v}"),
                },
            ),
            ("model", "night_glow") => {
                put("nightEmissive", "1".into());
                put("nightEmissiveColor", bytes(&v)?.iter().map(u8::to_string).collect::<Vec<_>>().join(" ").into());
            }
            ("model", "signal") => put("signalInstance", v),
            ("model", "color") => put("instanceColor", with(&v, 1.0)?),
            ("model", "color_2") => put("instanceColor1", with(&v, 1.0)?),
            ("model", "color_3") => put("instanceColor2", with(&v, 1.0)?),

            ("road" | "plane", "material") => put("material", v),
            ("road", "drivability") => put("drivability", v),
            ("road", "speed_limit") => put("speedLimit", v.to_string().into()),
            ("road", "lanes_left") => put("lanesLeft", v),
            ("road", "lanes_right") => put("lanesRight", v),
            ("road", "one_way") => put("oneWay", v),
            ("road", "gated") => put("gatedRoad", v),
            // For programs that do not find out themselves which lights a road has.
            ("road", "signals") => {}

            ("water", "color" | "underwater_color") => {
                let mut all = bytes(&v)?;
                all.push(255);
                put(if key == "color" { "baseColor" } else { "underwaterColor" }, json!(all));
            }
            ("water", "clarity" | "reflectivity") => put(&key, v),
            ("water", "waves") => put("overallWaveMagnitude", v),
            ("water", "ripples") => put("overallRippleMagnitude", v),
            ("water", "foam") => put("overallFoamOpacity", v),

            ("spot_light" | "point_light", "color") => put("color", with(&v, 1.0)?),
            ("spot_light" | "point_light", "brightness" | "intensity") | ("spot_light", "range") | ("point_light", "radius") => put(&key, v),
            ("spot_light", "inner_angle") => put("innerAngle", v),
            ("spot_light", "outer_angle") => put("outerAngle", v),
            ("spot_light" | "point_light", "shadows") => put("castShadows", v),
            ("spot_light" | "point_light", "on") => match v.as_str() {
                // The game switches these itself, and wants them off to begin with.
                Some("night") => {
                    put("isEnabled", false.into());
                    put("nightLight", "1".into());
                }
                Some("always") => put("isEnabled", true.into()),
                Some("never") => put("isEnabled", false.into()),
                _ => bail!("this program does not know when a light that is on {v} shines"),
            },

            // Grass in empty tiles, which only the editor shows.
            ("group", "automatic_ground") => {}

            ("sky", "brightness") => put("skyBrightness", v),
            ("sky", "shadow_distance") => put("shadowDistance", v),
            ("sky", "scattering") => put("mieScattering", v),
            ("sun", "latitude" | "longitude") => put(&key, v),
            ("sun", "axis_tilt") => put("axisTilt", v),
            ("sun", "time") => {
                put("startTime", v.clone());
                put("time", v);
            }
            ("fog", "color") => put("fogColor", with(&v, 1.0)?),
            ("fog", "density") => put("fogDensity", v),
            ("fog", "height") => put("fogAtmosphereHeight", v),
            ("fog", "visible_distance") => put("visibleDistance", v),
            ("clouds", "color") => put("baseColor", with(&v, 0.95)?),
            ("clouds", "coverage" | "height") => put(&key, v),
            ("clouds", "wind_speed") => put("windSpeed", v),
            ("plane", "picture_size") => {
                const SIDE: f64 = 128.0;
                let times = SIDE / v.as_f64().filter(|s| *s > 0.0).context("a picture has a size")?;
                put("squareSize", json!(SIDE));
                put("scaleU", json!(times));
                put("scaleV", json!(times));
            }
            _ => bail!("this program does not know the field {key:?} of a {kind}"),
        }
    }
    Ok((class, new))
}

/// The folder in the level of an object.
pub fn group(kind: &str, own: &str) -> String {
    match (kind, own) {
        ("start", _) => STARTS.into(),
        (_, "") => format!("{TOP}/generated"),
        _ => format!("{TOP}/generated/{own}"),
    }
}

/// The folders that every level has. `manual` is for what somebody makes in the game's own editor.
pub fn folders() -> Vec<Object> {
    let folder = |group: &str, name: &str, more: Value| {
        let mut fields = fixed(more);
        fields.insert("_no_position".into(), true.into());
        Object {
            class: "SimGroup".into(),
            group: group.into(),
            name: name.into(),
            pos: Default::default(),
            rot: None,
            scale: None,
            shape: None,
            nodes: vec![],
            fields,
        }
    };
    vec![
        folder("main", "MissionGroup", json!({"enabled": "1"})),
        folder(TOP, "PlayerDropPoints", json!({"enabled": "1"})),
        folder(TOP, "generated", json!({})),
        folder(TOP, "manual", json!({})),
    ]
}

const STAGE: [(&str, &str); 27] = [
    ("color", "baseColorFactor"),
    ("opacity", "opacityFactor"),
    ("color_map", "baseColorMap"),
    ("opacity_map", "opacityMap"),
    ("normal_map", "normalMap"),
    ("normal_strength", "normalMapStrength"),
    ("roughness", "roughnessFactor"),
    ("roughness_map", "roughnessMap"),
    ("metallic", "metallicFactor"),
    ("metallic_map", "metallicMap"),
    ("coat", "clearCoatFactor"),
    ("coat_roughness", "clearCoatRoughnessFactor"),
    ("coat_map", "clearCoatMap"),
    ("detail_scale", "detailScale"),
    ("detail_color_map", "detailMap"),
    ("detail_color_strength", "detailBaseColorMapStrength"),
    ("detail_normal_map", "detailNormalMap"),
    ("detail_normal_strength", "detailNormalMapStrength"),
    ("detail_roughness_map", "roughnessDetailMap"),
    ("detail_roughness_strength", "detailRoughnessMapStrength"),
    ("detail_opacity_map", "opacityDetailMap"),
    ("detail_opacity_strength", "detailOpacityMapStrength"),
    ("glow_color", "emissiveFactor"),
    ("glow_nits", "emissiveIntensityNits"),
    ("glow_map", "emissiveMap"),
    ("color_by_object_map", "colorPaletteMap"),
    ("glow", "emissive"),
];

pub fn material(own: &Fields) -> Result<Fields> {
    let mut new = fixed(json!({"class": "Material", "version": 1.5, "translucentBlendOp": "None"}));
    let mut stage = Fields::new();
    if asks(own) == Asks::Signal {
        new.insert("annotation".into(), "TRAFFIC_SIGNALS".into());
        stage.extend(fixed(json!({"baseColorMap": LENSES, "emissiveMap": LENSES, "colorPaletteMap": PALETTE})));
    }
    for (key, v) in own {
        if let Some((_, name)) = STAGE.iter().find(|(k, _)| k == key) {
            let v = match v.as_str().filter(|_| key.ends_with("_map")) {
                Some(path) => format!("{LEVEL}{path}").into(),
                None => v.clone(),
            };
            stage.insert((*name).into(), v);
            continue;
        }
        let mut put = |name: &str, v: Value| drop(new.insert(name.into(), v));
        match key.as_str() {
            "glow_by_object" => drop(stage.insert("instanceEmissive".into(), v.clone())),
            "color_by_object" => drop(stage.insert("instanceDiffuse".into(), v.clone())),
            "surface" => put("groundType", v.as_str().unwrap_or("").to_uppercase().into()),
            "blend" => {
                put("translucent", true.into());
                put(
                    "translucentBlendOp",
                    match v.as_str() {
                        Some("alpha") => "LerpAlpha".into(),
                        Some("premultiplied") => "PreMulAlpha".into(),
                        Some("add") => "AddAlpha".into(),
                        _ => bail!("this program does not know the blend {v}"),
                    },
                );
            }
            "depth_write" => put("translucentZWrite", v.clone()),
            "cutoff" => {
                put("alphaTest", true.into());
                put("alphaRef", v.clone());
            }
            "two_sided" => put("doubleSided", v.clone()),
            "shadows" => put("castShadows", v.clone()),
            "mirrors_sky" => put("dynamicCubemap", v.clone()),
            _ => bail!("this program does not know the field {key:?} of a material"),
        }
    }
    new.insert("Stages".into(), json!([stage, {}, {}, {}]));
    Ok(plain(new))
}

/// Leaves out what is the same as saying nothing, so that materials that look the same are one, whichever format they come from.
pub fn plain(mut json: Fields) -> Fields {
    for k in ["doubleSided", "translucentZWrite", "alphaTest", "translucent", "dynamicCubemap"] {
        if json.get(k) == Some(&Value::Bool(false)) {
            json.remove(k);
        }
    }
    if json.get("castShadows") == Some(&Value::Bool(true)) {
        json.remove("castShadows");
    }
    json.remove("materialTag0");
    json.entry("translucentBlendOp").or_insert_with(|| "None".into());
    json
}

/// One of the JSON files of the map: its name in the level, and its part of a tile.
pub fn loose(name: &str, own: Value) -> Result<(String, Value)> {
    Ok(match name {
        "parking.json" => {
            let spots = own.as_array().context("parking.json is no list")?;
            let spots = spots.iter().map(spot).collect::<Result<Vec<_>>>()?;
            let whole = json!({
                "name": "city.sites.json", "filename": "city.sites.json", "dir": LEVEL, "description": "Parking spots",
                "locations": [], "zones": [], "parkingSpots": spots
            });
            ("city.sites.json".into(), whole)
        }
        other => (other.to_owned(), own),
    })
}

fn spot(own: &Value) -> Result<Value> {
    let get = |k: &str| own.get(k).with_context(|| format!("a parking place has no {k}: {own}"));
    // The game wants the inverse of the turn from the place to the world.
    let (sin, cos) = (get("yaw")?.as_f64().context("yaw is a number")?.to_radians() / 2.0).sin_cos();
    let short = |v: f64| (v * 1e8).round() / 1e8 + 0.0;
    let custom = match own.get("chance") {
        Some(c) => json!({"names": ["probability"], "tags": {}, "types": {"probability": "number"}, "values": {"probability": c}}),
        None => json!({"names": [], "tags": {}, "types": {}, "values": {}}),
    };
    Ok(json!({
        "name": get("name")?, "pos": get("pos")?, "scl": get("size")?, "rot": [0, 0, short(-sin), short(cos)],
        "color": [1, 1, 1], "customFields": custom, "isMultiSpot": false,
        "spotAmount": 1, "spotDirection": "Left", "spotOffset": 0, "spotRotation": 0
    }))
}

/// What the game shows of the level before it is loaded. `starts` are the names of the starting locations that are in the map.
pub fn info(about: &Value, starts: &[&str], has: &dyn Fn(&str) -> bool) -> Result<Value> {
    const PREVIEW: &str = "groningen_preview.jpg";
    let told: Value = serde_json::from_str(TOLD).context("spawn_points.json")?;
    let told: Vec<&Value> = told["points"].as_array().into_iter().flatten().collect();
    let mut starts = starts.to_vec();
    starts.sort_by_key(|s| told.iter().position(|t| t["name"] == *s).unwrap_or(usize::MAX));
    let points = starts.iter().map(|s| match told.iter().find(|t| t["name"] == *s) {
        Some(t) => json!({
            "objectname": s, "translationId": t["title"], "description": t["about"], "preview": format!("art/generated/spawns/{s}.jpg")
        }),
        None => json!({"objectname": s, "translationId": s, "description": "", "preview": PREVIEW}),
    });
    let mut info = json!({
        "title": "Groningen", "previews": if has(PREVIEW) { vec![PREVIEW] } else { vec![] }, "size": [8192, 8192], "biome": "Dutch city",
        "roads": "Residential streets, canal quays, a DIY store car park, main roads and large car parks",
        "suitablefor": "Driving, traffic", "features": "Real buildings, traffic signs and street furniture",
        "supportsTraffic": true, "supportsTimeOfDay": true, "isAuxiliary": false,
        "defaultSpawnPointName": starts.first(), "spawnPoints": points.collect::<Vec<_>>()
    });
    for (k, v) in about.as_object().into_iter().flatten() {
        info[k] = v.clone();
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(kind: &str, own: Value, asks: Asks) -> Value {
        object(kind, fixed(own), asks).unwrap().1.into()
    }

    #[test]
    fn a_lamp_and_a_road_become_what_the_game_calls_them() {
        let lamp = json!({"range": 24, "inner_angle": 60, "outer_angle": 130, "color": [1, 0.84, 0.63], "shadows": false, "on": "night", "key": "a"});
        assert_eq!(
            fields("spot_light", lamp, Asks::Nothing),
            json!({"range": 24, "innerAngle": 60, "outerAngle": 130, "color": [1, 0.84, 0.63, 1], "castShadows": false, "isEnabled": false, "nightLight": "1", "persistentId": "a"})
        );
        let road = fields("road", json!({"speed_limit": 8.33, "lanes_left": 0, "one_way": true}), Asks::Nothing);
        assert_eq!((&road["speedLimit"], &road["lanesLeft"], &road["autoLanes"]), (&json!("8.33"), &json!(0), &json!(false)));
        assert_eq!(road["material"], "road_invisible");
        assert_eq!(fields("water", json!({"color": [0.086275, 0.14902, 0.117647]}), Asks::Nothing)["baseColor"], json!([22, 38, 30, 255]));
    }

    #[test]
    fn what_can_glow_is_dark_until_the_game_switches_it() {
        let plain = fields("model", json!({"collision": "mesh"}), Asks::Nothing);
        assert_eq!(plain, json!({"collisionType": "Visible Mesh Final", "decalType": "None", "useInstanceRenderData": true}));
        assert_eq!(fields("model", json!({}), Asks::Glow)["instanceColor"], json!([0, 0, 0, 1]));
        let lamp = fields("model", json!({"night_glow": [1.0, 0.839216, 0.627451]}), Asks::Nothing);
        assert_eq!((&lamp["nightEmissive"], &lamp["nightEmissiveColor"]), (&json!("1"), &json!("255 214 160")));
        let head = fields("model", json!({"signal": "north"}), Asks::Signal);
        assert_eq!((&head["dynamic"], &head["signalInstance"], &head["instanceColor2"]), (&json!("1"), &json!("north"), &json!([0, 0, 0, 1])));
    }

    #[test]
    fn what_is_not_known_is_an_error() {
        assert!(object("tram", Fields::new(), Asks::Nothing).is_err());
        assert!(object("model", fixed(json!({"weight": 3})), Asks::Nothing).is_err());
        assert!(material(&fixed(json!({"wet": true}))).is_err());
    }

    #[test]
    fn materials_have_their_pictures_in_the_level() {
        let own = json!({"color_map": "art/a.png", "surface": "asphalt", "cutoff": 80, "blend": "premultiplied", "two_sided": true, "roughness": 0.5});
        assert_eq!(
            Value::from(material(&fixed(own)).unwrap()),
            json!({
                "class": "Material", "version": 1.5, "groundType": "ASPHALT", "alphaTest": true, "alphaRef": 80, "translucent": true,
                "translucentBlendOp": "PreMulAlpha", "doubleSided": true,
                "Stages": [{"baseColorMap": "/levels/groningen/art/a.png", "roughnessFactor": 0.5}, {}, {}, {}]
            })
        );
        let lens = material(&fixed(json!({"color_by_object": true, "glow_by_object": true, "glow": true}))).unwrap();
        assert_eq!((&lens["Stages"][0]["colorPaletteMap"], &lens["Stages"][0]["emissiveMap"]), (&json!(PALETTE), &json!(LENSES)));
    }

    #[test]
    fn a_parking_place_is_turned_the_way_of_the_game() {
        let own = json!([{"name": "a", "pos": [1, 2, 3], "size": [2.4, 5.2, 3], "yaw": 30.0, "chance": 0.45}]);
        let (name, all) = loose("parking.json", own).unwrap();
        let spot = &all["parkingSpots"][0];
        assert_eq!((name.as_str(), &spot["rot"]), ("city.sites.json", &json!([0, 0, -0.25881905, 0.96592583])));
        assert_eq!(spot["customFields"]["values"]["probability"], 0.45);
    }

    #[test]
    fn a_starting_location_that_nobody_described_is_there_too() {
        let info = info(&json!({"title": "G"}), &["new", "spawn_station", "spawn_groningen"], &|_| true).unwrap();
        assert_eq!((&info["title"], &info["defaultSpawnPointName"]), (&json!("G"), &json!("spawn_groningen")));
        let names: Vec<&Value> = info["spawnPoints"].as_array().unwrap().iter().map(|p| &p["translationId"]).collect();
        assert_eq!(names, ["Praxis car park", "Main station", "new"]);
    }
}
