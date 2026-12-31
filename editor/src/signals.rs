//! What a traffic light means for traffic: a `signal` object stands beside the models of the light, as a light beside those of a lamp. It
//! says which of `signals.json` it is, where one stops for it and on which road; that road lists it in turn.

use std::collections::HashMap;

use anyhow::Result;
use glam::{Vec2, Vec3};
use serde_json::{Value, json};
use shared::tile::KEY_FIELD;

use crate::model::{Kind, Object, World};

/// Fields that say which one thing something is, so that no new one takes them over from another.
pub const OWN_FIELDS: [&str; 5] = [KEY_FIELD, "signal", "stop", "road", "signals"];

#[derive(Debug, PartialEq)]
pub struct Signal {
    pub at: Vec3,
    /// Has length 1: from the light towards those who have to look at it.
    pub facing: Vec3,
    pub stop: Option<Vec3>,
}

fn point(v: &Value) -> Option<[f64; 3]> {
    let [x, y, z] = v.as_array()?.as_slice() else {
        return None;
    };
    Some([x.as_f64()?, y.as_f64()?, z.as_f64()?])
}

/// None when the object is no signal.
pub fn of(o: &Object) -> Option<Signal> {
    if o.kind != Kind::Signal {
        return None;
    }
    let to = o.rot.map_or(Vec3::Y, |r| Vec3::new(r[3] as f32, r[4] as f32, r[5] as f32));
    let stop = o.fields().get("stop").and_then(point).map(|p| Vec3::from(p.map(|v| v as f32)));
    Some(Signal {
        at: o.position(),
        facing: to.try_normalize().unwrap_or(Vec3::Y),
        stop: stop.filter(|p| p.is_finite()),
    })
}

/// Takes the stop point of a signal along when the signal is shifted.
pub fn shift(o: &mut Object, by: [f64; 3]) -> Result<()> {
    if o.kind != Kind::Signal {
        return Ok(());
    }
    let mut fields = o.fields();
    if let Some(p) = fields.get("stop").and_then(point) {
        fields.insert("stop".into(), json!([p[0] + by[0], p[1] + by[1], p[2] + by[2]]));
        o.extra = serde_json::to_string(&fields)?;
    }
    Ok(())
}

/// Metres from `p` to the nearest side of the road, seen from above; 0 on it.
fn off_road(road: &Object, p: Vec2) -> f32 {
    let node = |n: &[f64; 4]| (Vec2::new(n[0] as f32, n[1] as f32), n[3] as f32 / 2.0);
    let off = road.nodes.windows(2).map(|w| {
        let ((a, half_a), (b, half_b)) = (node(&w[0]), node(&w[1]));
        let t = ((p - a).dot(b - a) / (b - a).length_squared().max(1e-6)).clamp(0.0, 1.0);
        (p.distance(a.lerp(b, t)) - (half_a + (half_b - half_a) * t)).max(0.0)
    });
    off.fold(f32::INFINITY, f32::min)
}

fn texts(v: Option<&Value>) -> impl Iterator<Item = &str> {
    v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// What does not fit between signals and roads, over the whole map: object number and what to say.
pub fn faults(world: &World) -> Vec<(u64, String)> {
    /// A stop line may reach a little further than the road of the traffic network is wide.
    const NEAR: f32 = 1.0;
    let mut out = vec![];
    let mut roads: HashMap<String, Vec<(&Object, serde_json::Map<String, Value>)>> = HashMap::new();
    let mut signals = vec![];
    for o in world.objects.values() {
        match o.kind {
            Kind::Road => {
                let fields = o.fields();
                if let Some(key) = fields.get(KEY_FIELD).and_then(Value::as_str) {
                    roads.entry(key.to_owned()).or_default().push((o, fields));
                }
            }
            Kind::Signal => signals.push((o, o.fields())),
            _ => {}
        }
    }
    // (road, signal) of all signals that name one.
    let mut named: Vec<(&str, &str)> = vec![];
    for (o, fields) in &signals {
        let id = o.id;
        let text = |key| fields.get(key).and_then(Value::as_str);
        let (Some(name), Some(key), Some(stop)) = (text("signal"), text("road"), of(o).and_then(|s| s.stop)) else {
            out.push((id, format!("signal {id} needs `signal`, `stop` and `road`")));
            continue;
        };
        named.push((key, name));
        let Some(pieces) = roads.get(key) else {
            out.push((id, format!("signal {id} names the road {key}, which is not here")));
            continue;
        };
        if !pieces.iter().any(|(_, f)| texts(f.get("signals")).any(|s| s == name)) {
            out.push((id, format!("the road of signal {id} does not have {name:?} in its `signals`")));
        }
        let off = pieces.iter().map(|(r, _)| off_road(r, stop.truncate())).fold(f32::INFINITY, f32::min);
        if off > NEAR {
            out.push((id, format!("the stop point of signal {id} lies {off:.1} m beside its road")));
        }
    }
    for (key, pieces) in &roads {
        for (road, fields) in pieces {
            for name in texts(fields.get("signals")).filter(|n| !named.contains(&(&**key, *n))) {
                out.push((road.id, format!("road {} lists the signal {name:?}, which no signal object puts on it", road.id)));
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Draft;

    fn object(kind: Kind, fields: Value) -> Object {
        Object {
            id: 0,
            kind,
            group: "".into(),
            name: String::new(),
            pos: [2.0, 20.0, 3.0],
            rot: None,
            scale: None,
            shape: None,
            nodes: match kind {
                Kind::Road => vec![[0.0, 0.0, 0.0, 6.0], [0.0, 40.0, 0.0, 6.0]],
                _ => vec![],
            },
            extra: fields.to_string(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    fn faults_of(road: Value, signal: Value) -> Vec<String> {
        let mut w = World::default();
        let mut d = Draft::default();
        for mut o in [object(Kind::Road, road), object(Kind::Signal, signal)] {
            o.id = w.new_id();
            d.objects.push((o.id, Some(o)));
        }
        w.commit("a", "test", d);
        faults(&w).into_iter().map(|f| f.1).collect()
    }

    #[test]
    fn a_signal_and_its_road_name_each_other() {
        let road = json!({"key": "r", "signals": ["north"]});
        let signal = |stop: [f64; 3]| json!({"signal": "north", "road": "r", "stop": stop});
        assert_eq!(faults_of(road.clone(), signal([2.0, 15.0, 0.0])), Vec::<String>::new());
        assert!(faults_of(road.clone(), signal([9.0, 15.0, 0.0]))[0].contains("6.0 m beside"));
        assert!(faults_of(json!({"key": "r"}), signal([2.0, 15.0, 0.0]))[0].contains("`signals`"));
        let alone = faults_of(road.clone(), json!({"signal": "north"}));
        assert!(alone.iter().any(|f| f.contains("needs")) && alone.iter().any(|f| f.contains("no signal object")));
        assert!(faults_of(json!({"key": "s"}), signal([2.0, 15.0, 0.0]))[0].contains("not here"));
    }

    #[test]
    fn the_stop_point_is_shifted_with_the_signal() {
        let mut o = object(Kind::Signal, json!({"stop": [1.0, 2.0, 0.0]}));
        shift(&mut o, [10.0, 0.0, 0.5]).unwrap();
        assert_eq!(of(&o).unwrap().stop, Some(Vec3::new(11.0, 2.0, 0.5)));
    }
}
