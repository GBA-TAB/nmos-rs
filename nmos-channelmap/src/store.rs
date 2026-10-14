// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The map on disk: `{"map": {"<output>": [null | {"input", "channel_index"}, ...]}}`, written
//! atomically (temporary file, fsync, rename). A file that cannot be read is set aside as
//! `<file>.corrupt` and the map starts empty.

use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};

use crate::model::Map;

pub fn load(path: &Path) -> Map {
    let Ok(text) = std::fs::read_to_string(path) else { return Map::new() };
    match serde_json::from_str::<Value>(&text).ok().and_then(|v| parse(&v)) {
        Some(m) => m,
        None => {
            let aside = path.with_extension("json.corrupt");
            tracing::error!(path = %path.display(), aside = %aside.display(), "IS-08: the saved map is unreadable, set aside; starting unmapped");
            let _ = std::fs::rename(path, aside);
            Map::new()
        }
    }
}

fn parse(v: &Value) -> Option<Map> {
    let mut map = Map::new();
    for (output, chans) in v.get("map")?.as_object()? {
        let entries = chans
            .as_array()?
            .iter()
            .map(|e| match e {
                Value::Null => Some(None),
                e => Some(Some((e.get("input")?.as_str()?.to_string(), e.get("channel_index")?.as_u64()? as usize))),
            })
            .collect::<Option<Vec<_>>>()?;
        map.insert(output.clone(), entries);
    }
    Some(map)
}

pub fn save(path: &Path, map: &Map) -> std::io::Result<()> {
    let v = json!({ "map": map.iter().map(|(o, chans)| (o.clone(), chans.iter().map(|e| match e {
        Some((input, ch)) => json!({ "input": input, "channel_index": ch }),
        None => Value::Null,
    }).collect::<Vec<_>>())).map(|(o, v)| (o, Value::Array(v))).collect::<serde_json::Map<_, _>>() });
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(&v)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_map_reads_back_and_an_unreadable_one_is_set_aside() {
        let dir = std::env::temp_dir().join(format!("nmos-channelmap-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("is08.json");
        let mut m = Map::new();
        m.insert("pool".into(), vec![Some(("in-1".into(), 3)), None]);
        save(&p, &m).unwrap();
        assert_eq!(load(&p), m);
        std::fs::write(&p, "{not json").unwrap();
        assert!(load(&p).is_empty());
        assert!(dir.join("is08.json.corrupt").exists());
        assert!(load(&dir.join("absent.json")).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
