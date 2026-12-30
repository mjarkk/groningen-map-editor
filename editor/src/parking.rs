//! Where one car can park: `parkingSpots` in `city.sites.json`, one of the files of the level (see `files`).

use std::sync::Arc;

use glam::{Quat, Vec3};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;

use crate::model::World;

pub const FILE: &str = "city.sites.json";
pub const LIST: &str = "parkingSpots";

/// Corners on the ground, in order around the place.
pub type Outline = [Vec3; 4];

#[derive(Deserialize)]
struct Spot {
    pos: [f32; 3],
    rot: [f32; 4],
    scl: [f32; 3],
}

impl Spot {
    fn outline(&self) -> Option<Outline> {
        // The file has the inverse of the rotation from the place to the world.
        let turn = Quat::from_array(self.rot).normalize().inverse();
        let side = turn * Vec3::X * self.scl[0] / 2.0;
        let ahead = turn * Vec3::Y * self.scl[1] / 2.0;
        let middle = Vec3::from(self.pos);
        let corners = [-side - ahead, side - ahead, side + ahead, ahead - side].map(|v| middle + v);
        corners.iter().all(|c| c.is_finite()).then_some(corners)
    }
}

fn read(bytes: &[u8]) -> Vec<Outline> {
    let Ok(mut all) = serde_json::from_slice::<Value>(bytes) else {
        return vec![];
    };
    let Some(Value::Array(spots)) = all.get_mut(LIST).map(Value::take) else {
        return vec![];
    };
    let spots = spots.into_iter().filter_map(|v| serde_json::from_value::<Spot>(v).ok());
    spots.filter_map(|s| s.outline()).collect()
}

/// Leaves out entries that are not a place: other people wrote them.
pub fn outlines(world: &World) -> Arc<Vec<Outline>> {
    /// The window asks for every picture, and the file has some MB.
    static LAST: Mutex<Option<(String, Arc<Vec<Outline>>)>> = Mutex::new(None);
    let Some(file) = world.files.get(FILE) else {
        return Arc::default();
    };
    let version = file.version();
    let mut last = LAST.lock();
    if let Some((of, known)) = &*last
        && *of == version
    {
        return known.clone();
    }
    let new = Arc::new(file.bytes().map_or_else(|_| vec![], |b| read(&b)));
    *last = Some((version, new.clone()));
    new
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn places_are_turned_as_the_rules_say() {
        let spot = |degrees: f32| {
            let (s, c) = (degrees.to_radians() / 2.0).sin_cos();
            json!({"pos": [10, 20, 3], "rot": [0, 0, -s, c], "scl": [2, 6, 3]})
        };
        let file = json!({LIST: [spot(0.0), spot(30.0)]});
        let all = read(file.to_string().as_bytes());
        let ahead = |o: &Outline| ((o[2] + o[3]) / 2.0 - (o[0] + o[1]) / 2.0) / 6.0;
        assert!(ahead(&all[0]).distance(Vec3::Y) < 1e-4, "its length runs north");
        let turned = Vec3::new(-0.5, 0.75_f32.sqrt(), 0.0);
        assert!(ahead(&all[1]).distance(turned) < 1e-4, "counterclockwise, seen from above");
        assert!((all[1][0].distance(all[1][1]) - 2.0).abs() < 1e-4);
        let middle = all[1].iter().sum::<Vec3>() / 4.0;
        assert!(middle.distance(Vec3::new(10.0, 20.0, 3.0)) < 1e-4);
    }

    #[test]
    fn what_is_no_place_is_left_out() {
        let good = json!({"pos": [0, 0, 0], "rot": [0, 0, 0, 1], "scl": [2.4, 5.2, 3]});
        let file = json!({LIST: [
            good,
            {"pos": [0, 0, 0]},
            "x",
            {"pos": [1e300, 0, 0], "rot": [0, 0, 0, 1], "scl": [2.4, 5.2, 3]},
            {"pos": [0, 0, 0], "rot": [0, 0, 0, 0], "scl": [2.4, 5.2, 3]},
        ]});
        assert_eq!(read(file.to_string().as_bytes()).len(), 1);
        assert!(read(b"[]").is_empty());
        assert!(read(b"{").is_empty());
    }
}
