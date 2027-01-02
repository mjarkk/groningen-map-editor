//! Designs that a server begins with. `starters/` has them as JSON, one file for each name. What is known about their sizes and colours is in `docs/signs.md`.

use super::Design;

macro_rules! files {
    ($($name:literal,)*) => {
        &[$(($name, include_str!(concat!("starters/", $name, ".json")))),*]
    };
}

const FILES: &[(&str, &str)] = files![
    "bus-stop",
    "cycle-moped-path",
    "cycle-path",
    "dead-end",
    "direction-arrow",
    "direction-cycle",
    "direction-road",
    "footpath",
    "give-way",
    "keep-side",
    "no-entry",
    "no-parking",
    "no-stopping",
    "no-vehicles",
    "one-way",
    "parking",
    "pedestrian-crossing",
    "place-name",
    "priority-crossing",
    "priority-road",
    "roundabout",
    "speed-limit",
    "speed-zone",
    "speed-zone-end",
    "stop",
    "street-name",
    "street-name-post",
    "sub-plate",
];

/// Name and design, in the order of the names.
pub fn all() -> Vec<(&'static str, Design)> {
    // A test reads all of them.
    let read = |json| serde_json::from_str(json).expect("a design in the program");
    FILES.iter().map(|(name, json)| (*name, read(json))).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::signs::check_name;

    #[test]
    fn every_file_is_in_the_list_and_passes_the_check() {
        let folder = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/signs/starters")).unwrap();
        let files = folder.map(|f| f.unwrap().file_name().into_string().unwrap());
        let files: BTreeSet<String> = files.map(|f| f.strip_suffix(".json").unwrap().to_owned()).collect();
        assert!(files.iter().eq(all().iter().map(|(name, _)| name)));
        for (name, design) in all() {
            check_name(name).unwrap();
            design.check().unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}
