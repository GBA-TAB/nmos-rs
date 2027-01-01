//! The class manager's knowledge: every control class and datatype descriptor this device
//! implements, from the vendored AMWA models (`spec/`, served as they are) plus the MS-05-02
//! primitives (built into the framework, so there is no model file for them).
use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::{Value, json};

use crate::spec_files;

/// MS-05-02's primitive datatypes (`NcDatatypeType` Primitive = 0).
const PRIMITIVES: &[(&str, &str)] = &[
    ("NcBoolean", "Boolean primitive type"),
    ("NcInt16", "short"),
    ("NcInt32", "long"),
    ("NcInt64", "longlong"),
    ("NcUint16", "unsignedshort"),
    ("NcUint32", "unsignedlong"),
    ("NcUint64", "unsignedlonglong"),
    ("NcFloat32", "unrestricted float"),
    ("NcFloat64", "unrestricted double"),
    ("NcString", "UTF-8 string"),
];

pub struct Registry {
    /// By class id.
    classes: BTreeMap<Vec<i64>, Value>,
    /// By name.
    datatypes: BTreeMap<String, Value>,
}

pub fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(Registry::load)
}

/// The class a class derives from: the id less its last index, and less a vendor authority key
/// (0 or a negated organization id) that would then end it (`[1,2,2,1,0,1]` -> `[1,2,2,1]`).
pub fn parent_of(class_id: &[i64]) -> Option<Vec<i64>> {
    if class_id.len() <= 1 {
        return None;
    }
    let mut p = class_id[..class_id.len() - 1].to_vec();
    if p.len() > 1 && p.last().is_some_and(|k| *k <= 0) {
        p.pop();
    }
    Some(p)
}

/// `class_id` is `base` or derives from it.
pub fn derives_from(class_id: &[i64], base: &[i64]) -> bool {
    let mut c = Some(class_id.to_vec());
    while let Some(id) = c {
        if id == base {
            return true;
        }
        c = parent_of(&id);
    }
    false
}

impl Registry {
    fn load() -> Self {
        let mut classes = BTreeMap::new();
        for text in spec_files::CLASSES {
            let v: Value = serde_json::from_str(text).expect("vendored class model is JSON");
            let id: Vec<i64> = serde_json::from_value(v["classId"].clone()).expect("class model has a classId");
            classes.insert(id, v);
        }
        let mut datatypes = BTreeMap::new();
        for text in spec_files::DATATYPES {
            let v: Value = serde_json::from_str(text).expect("vendored datatype model is JSON");
            let name = v["name"].as_str().expect("datatype model has a name").to_string();
            datatypes.insert(name, v);
        }
        for (name, description) in PRIMITIVES {
            datatypes.insert(
                name.to_string(),
                json!({ "description": description, "name": name, "type": 0, "constraints": null }),
            );
        }
        Registry { classes, datatypes }
    }

    pub fn class(&self, id: &[i64]) -> Option<&Value> {
        self.classes.get(id)
    }

    pub fn classes(&self) -> impl Iterator<Item = &Value> {
        self.classes.values()
    }

    pub fn datatypes(&self) -> impl Iterator<Item = &Value> {
        self.datatypes.values()
    }

    /// A class descriptor; with `inherited`, its properties, methods and events include every
    /// ancestor's (the class's own first).
    pub fn class_descriptor(&self, id: &[i64], inherited: bool) -> Option<Value> {
        let mut d = self.class(id)?.clone();
        if inherited {
            let mut p = parent_of(id);
            while let Some(pid) = p {
                if let Some(parent) = self.class(&pid) {
                    for key in ["properties", "methods", "events"] {
                        let extra = parent[key].as_array().cloned().unwrap_or_default();
                        if let Some(list) = d[key].as_array_mut() {
                            list.extend(extra);
                        }
                    }
                }
                p = parent_of(&pid);
            }
        }
        Some(d)
    }

    /// A datatype descriptor; with `inherited`, a struct's fields include its parents'.
    pub fn datatype_descriptor(&self, name: &str, inherited: bool) -> Option<Value> {
        let mut d = self.datatypes.get(name)?.clone();
        if inherited {
            let mut parent = d["parentType"].as_str().map(str::to_string);
            while let Some(pn) = parent {
                let Some(p) = self.datatypes.get(&pn) else { break };
                // get_mut, not d["fields"]: serde_json's IndexMut inserts a null "fields" into a typedef, and
                // MS-05-02 tools then read the typedef as a struct (AMWA IS-12-01 test_ms05_14)
                if let (Some(fields), Some(extra)) = (d.get_mut("fields").and_then(Value::as_array_mut), p["fields"].as_array()) {
                    fields.extend(extra.iter().cloned());
                }
                parent = p["parentType"].as_str().map(str::to_string);
            }
        }
        Some(d)
    }

    /// A property's descriptor on a class or one of its ancestors.
    pub fn property(&self, class_id: &[i64], level: i64, index: i64) -> Option<&Value> {
        let mut c = Some(class_id.to_vec());
        while let Some(id) = c {
            if let Some(p) = self.class(&id).and_then(|d| {
                d["properties"].as_array()?.iter().find(|p| p["id"]["level"] == level && p["id"]["index"] == index)
            }) {
                return Some(p);
            }
            c = parent_of(&id);
        }
        None
    }

    /// A method's descriptor on a class or one of its ancestors.
    pub fn method(&self, class_id: &[i64], level: i64, index: i64) -> Option<&Value> {
        let mut c = Some(class_id.to_vec());
        while let Some(id) = c {
            if let Some(m) = self.class(&id).and_then(|d| {
                d["methods"].as_array()?.iter().find(|m| m["id"]["level"] == level && m["id"]["index"] == index)
            }) {
                return Some(m);
            }
            c = parent_of(&id);
        }
        None
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn the_models_load_and_derive() {
        let r = registry();
        assert_eq!(r.class(&[1]).unwrap()["name"], "NcObject");
        assert_eq!(r.class(&[1, 2, 2, 1]).unwrap()["name"], "NcReceiverMonitor");
        assert_eq!(r.class(&[1, 2, 2, 1, 0, 1]).unwrap()["name"], "MaAudioReceiverMonitor");
        assert_eq!(parent_of(&[1, 2, 2, 1, 0, 1]), Some(vec![1, 2, 2, 1]));
        assert!(derives_from(&[1, 2, 2, 2, 0, 1], &[1, 2, 2]));
        assert!(!derives_from(&[1, 2, 2, 2], &[1, 2, 2, 1]));
        assert!(r.datatype_descriptor("NcBoolean", false).is_some());
        assert!(r.datatype_descriptor("NcCounter", false).is_some());
    }

    #[test]
    fn inherited_descriptors_carry_the_ancestors_members() {
        let r = registry();
        let d = r.class_descriptor(&[1, 2, 2, 1, 0, 1], true).unwrap();
        let names: Vec<&str> = d["properties"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
        for n in ["channelPresence", "streamStatus", "overallStatus", "enabled", "touchpoints", "classId"] {
            assert!(names.contains(&n), "{n} missing");
        }
        assert_eq!(r.property(&[1, 2, 2, 1, 0, 1], 4, 11).unwrap()["name"], "streamStatus");
        assert_eq!(r.method(&[1, 2, 2, 1], 1, 1).unwrap()["name"], "Get");
    }

    #[test]
    fn every_type_a_class_names_is_known() {
        let r = registry();
        for id in [vec![1, 2, 2, 1, 0, 1], vec![1, 2, 2, 2, 0, 1], vec![1, 2, 2, 1, 0, 2], vec![1, 2, 2, 2, 0, 2], vec![1, 2, 2, 0, 4]] {
            let d = r.class_descriptor(&id, true).unwrap();
            for p in d["properties"].as_array().unwrap() {
                let t = p["typeName"].as_str().unwrap_or("");
                assert!(t.is_empty() || r.datatype_descriptor(t, false).is_some(), "{id:?} {}: {t} unknown", p["name"]);
            }
        }
        assert_eq!(r.property(&[1, 2, 2, 2, 0, 1], 5, 6).unwrap()["typeName"], "MaClockStatus");
        for id in [[1, 2, 2, 1, 0, 1], [1, 2, 2, 2, 0, 1], [1, 2, 2, 1, 0, 2], [1, 2, 2, 2, 0, 2]] {
            assert_eq!(r.property(&id, 5, 7).unwrap()["typeName"], "MaForeignClock", "{id:?}");
        }
        // a struct's field types are known too
        for f in r.datatype_descriptor("MaForeignClock", true).unwrap()["fields"].as_array().unwrap() {
            assert!(r.datatype_descriptor(f["typeName"].as_str().unwrap(), false).is_some(), "{}", f["name"]);
        }
    }

    #[test]
    fn an_inherited_typedef_gets_no_fields() {
        let r = registry();
        for (name, struct_) in [("NcUuid", false), ("NcClassId", false), ("NcDatatypeDescriptorStruct", true)] {
            let d = r.datatype_descriptor(name, true).unwrap();
            assert_eq!(d.get("fields").is_some(), struct_, "{name}: {d}");
            assert_eq!(r.datatype_descriptor(name, false).unwrap().get("fields").is_some(), struct_, "{name}");
        }
        // a struct still gets its parents' fields
        let s = r.datatype_descriptor("NcDatatypeDescriptorStruct", true).unwrap();
        let names: Vec<_> = s["fields"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"fields") && names.contains(&"name"), "{names:?}");
    }
}
