//! What gives light: the spot lights and point lights, which lie in tiles like all other things.

use anyhow::{Context, Result};
use glam::{DVec3, Vec3};
use serde_json::Value;

use crate::model::{Kind, Object};

/// Axes of a light that shines straight down.
pub const DOWN: [f64; 9] = [1., 0., 0., 0., 0., -1., 0., 1., 0.];

/// Fields of a street lamp that is lit at night.
pub const LAMP: &str = r#"{"brightness":0.17,"color":[1,0.84,0.63],"inner_angle":60,"intensity":850,"on":"night","outer_angle":130,"range":24,"shadows":false}"#;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub at: Vec3,
    /// None: it shines all around.
    pub beam: Option<Beam>,
    /// Metres.
    pub reach: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Beam {
    /// Has length 1.
    pub to: Vec3,
    /// Degrees from edge to edge. Brightest within `inner`, dark outside `outer`.
    pub inner: f32,
    pub outer: f32,
}

/// None when the object is no light.
pub fn of(o: &Object) -> Option<Light> {
    let spot = match o.kind {
        Kind::SpotLight => true,
        Kind::PointLight => false,
        _ => return None,
    };
    let fields = o.fields();
    // `or` is for a field that is missing.
    let number = |key: &str, or: f32, most: f32| {
        let v = fields.get(key).and_then(Value::as_f64).map(|v| v as f32).filter(|v| v.is_finite());
        v.unwrap_or(or).clamp(0.0, most)
    };
    let reach = |key, or| number(key, or, 1000.0);
    let beam = || {
        // It shines along its own y axis.
        let to = o.rot.map_or(Vec3::Y, |r| Vec3::new(r[3] as f32, r[4] as f32, r[5] as f32));
        let outer = number("outer_angle", 45.0, 180.0);
        Beam {
            to: to.try_normalize().unwrap_or(Vec3::Y),
            inner: number("inner_angle", 40.0, outer),
            outer,
        }
    };
    Some(Light {
        at: o.position(),
        beam: spot.then(beam),
        reach: if spot { reach("range", 10.0) } else { reach("radius", 5.0) },
    })
}

impl Light {
    pub fn describe(&self) -> String {
        let reach = self.reach;
        match &self.beam {
            Some(b) => {
                // Without a minus in front of zero.
                let [x, y, z] = b.to.to_array().map(|v| (v * 100.0).round() / 100.0 + 0.0);
                format!("shines towards [{x}, {y}, {z}], {:.0} degrees wide, {reach:.0} m far", b.outer)
            }
            None => format!("shines all around, {reach:.0} m far"),
        }
    }
}

/// Axes of a light that shines in the direction `to`, of any length but zero.
pub fn aimed(to: [f64; 3]) -> Result<[f64; 9]> {
    let y = DVec3::from(to)
        .try_normalize()
        .context("`aim` is a direction [x, y, z], such as [0, 0, -1] for straight down")?;
    let up = if y.z.abs() > 0.999 { DVec3::Y } else { DVec3::Z };
    let x = y.cross(up).normalize();
    let z = x.cross(y);
    Ok([x.x, x.y, x.z, y.x, y.y, y.z, z.x, z.y, z.z])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn light(kind: Kind, rot: Option<[f64; 9]>, fields: Value) -> Object {
        Object {
            id: 1,
            kind,
            group: "".into(),
            name: String::new(),
            pos: [1.0, 2.0, 3.0],
            rot,
            scale: None,
            shape: None,
            nodes: vec![],
            extra: fields.to_string(),
            tile: None,
            rev: 0,
            by: "".into(),
            why: "".into(),
            at: 0,
        }
    }

    #[test]
    fn a_light_shines_where_it_is_aimed() {
        assert_eq!(aimed([0.0, 0.0, -3.0]).unwrap(), DOWN);
        for to in [[0.0, 0.0, -1.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [3.0, -4.0, -2.0], [0.01, 0.0, -1.0]] {
            let axes = aimed(to).unwrap();
            let [x, y, z] = [0, 3, 6].map(|i| DVec3::new(axes[i], axes[i + 1], axes[i + 2]));
            assert!(x.cross(y).distance(z) < 1e-9 && (x.length() - 1.0).abs() < 1e-9, "a pure turn for {to:?}");
            let seen = of(&light(Kind::SpotLight, Some(axes), json!({}))).unwrap().beam.unwrap().to;
            assert!(seen.as_dvec3().distance(DVec3::from(to).normalize()) < 1e-6);
        }
        assert!(aimed([0.0; 3]).is_err());
        assert!(aimed([1e300, 1e300, 0.0]).is_err());
    }

    #[test]
    fn fields_of_others_cannot_break_it() {
        let of = |kind, rot, fields| of(&light(kind, rot, fields));
        let lamp = of(Kind::SpotLight, Some(DOWN), serde_json::from_str(LAMP).unwrap()).unwrap();
        assert_eq!(lamp.describe(), "shines towards [0, 0, -1], 130 degrees wide, 24 m far");
        let odd = json!({"range": 12, "outer_angle": 1e300, "inner_angle": -5});
        let odd = of(Kind::SpotLight, Some([0.0; 9]), odd).unwrap();
        assert_eq!((odd.reach, odd.beam.unwrap()), (12.0, Beam { to: Vec3::Y, inner: 0.0, outer: 45.0 }));
        let narrow = of(Kind::SpotLight, None, json!({"outer_angle": 20, "inner_angle": 90})).unwrap().beam.unwrap();
        assert_eq!((narrow.inner, narrow.outer), (20.0, 20.0));
        let globe = of(Kind::PointLight, None, json!({"radius": [1]})).unwrap();
        assert_eq!((globe.reach, globe.beam), (5.0, None));
        assert!(of(Kind::Model, None, json!({"range": 5})).is_none());
    }
}
