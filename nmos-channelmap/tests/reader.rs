// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The mapped reader against a scratch domain on tmpfs: two writers, picks across both, a channel
//! one flow lacks, an absent flow, and a writer that re-creates its flow.
//!
//!   MXL_LIB=/opt/mxl-stack/lib/mxl/libmxl.so cargo test -p nmos-channelmap --features reader --test reader
//!
//! Skipped when libmxl is not there.

#![cfg(feature = "reader")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nmos_channelmap::reader::MappedReader;

const PERIOD: usize = 96;

fn flow_def(id: &str, f: usize, channels: usize) -> String {
    let ns = uuid::Uuid::from_u128(0x5a1e_c0de_0000_4000_8000_0000_0000_0002);
    serde_json::json!({
        "id": id, "label": format!("mapped {f}"), "description": "mapped reader test",
        "source_id": uuid::Uuid::new_v5(&ns, format!("source{f}").as_bytes()).to_string(),
        "device_id": uuid::Uuid::new_v5(&ns, b"device").to_string(),
        "format": "urn:x-nmos:format:audio", "media_type": "audio/float32",
        "sample_rate": { "numerator": 48000, "denominator": 1 }, "channel_count": channels,
        "bit_depth": 32, "parents": [],
        "tags": { "urn:x-nmos:tag:grouphint/v1.0": [format!("mapped{f}:audio")] },
        "version": "0:0",
    })
    .to_string()
}

/// Writes `value = flow * 100 + channel + generation * 1000` on every channel, each period, until stopped.
fn writer(inst: Arc<mxl::MxlInstance>, id: String, f: usize, channels: usize, generation: usize, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    let (w, _, _) = inst.create_flow_writer(&flow_def(&id, f, channels), None).expect("writer");
    let w = w.to_samples_writer().expect("samples writer");
    std::thread::spawn(move || {
        let rate = mxl::Rational { numerator: 48_000, denominator: 1 };
        let mut idx = inst.get_current_index(&rate);
        while !stop.load(Ordering::Relaxed) {
            if let Ok(mut a) = w.open_samples(idx, PERIOD) {
                for c in 0..channels {
                    if let Ok((d1, d2)) = a.channel_data_mut(c) {
                        let v = (generation * 1000 + f * 100 + c) as f32;
                        for x in d1.chunks_exact_mut(4).chain(d2.chunks_exact_mut(4)) {
                            x.copy_from_slice(&v.to_le_bytes());
                        }
                    }
                }
                let _ = a.commit();
            }
            idx += PERIOD as u64;
            if let Ok(d) = inst.get_duration_until_index(idx, &rate) {
                if d > Duration::ZERO {
                    inst.sleep_for(d);
                }
            }
        }
        let _ = w.destroy();
    })
}

/// Polls and reads one block behind the head; the first sample of each plane.
fn block(r: &mut MappedReader, inst: &mxl::MxlInstance) -> (Vec<f32>, Vec<String>) {
    let mut planes = vec![Vec::new(); r.channels()];
    let p = r.poll(inst);
    if let Some(head) = p.head {
        r.read(head.saturating_sub(PERIOD as u64), PERIOD, &mut planes);
    }
    (planes.iter().map(|p| p.first().copied().unwrap_or(f32::NAN)).collect(), p.missing)
}

#[test]
fn picks_across_flows_silence_for_what_is_missing_and_a_restarted_writer_is_followed() {
    let lib = std::env::var("MXL_LIB").unwrap_or_else(|_| "/opt/mxl-stack/lib/mxl/libmxl.so".into());
    if !std::path::Path::new(&lib).exists() {
        eprintln!("skipped: no libmxl at {lib}");
        return;
    }
    let domain = format!("/dev/shm/mxl-mapped-test-{}", std::process::id());
    std::fs::create_dir_all(&domain).unwrap();
    let inst = Arc::new(mxl::MxlInstance::new(mxl::load_api(&lib).unwrap(), &domain, "").unwrap());
    let ids: Vec<String> = (0..3).map(|f| uuid::Uuid::from_u128(0x1000 + f).to_string()).collect();
    let stop = Arc::new(AtomicBool::new(false));
    let w0 = writer(inst.clone(), ids[0].clone(), 0, 4, 0, stop.clone());
    let stop1 = Arc::new(AtomicBool::new(false));
    let w1 = writer(inst.clone(), ids[1].clone(), 1, 2, 0, stop1.clone());
    std::thread::sleep(Duration::from_millis(200));

    // flow 1 ch 1, flow 0 ch 3, unmapped, flow 1 ch 5 (it has 2), flow 2 (absent)
    let picks = vec![Some((ids[1].clone(), 1)), Some((ids[0].clone(), 3)), None, Some((ids[1].clone(), 5)), Some((ids[2].clone(), 0))];
    let mut r = MappedReader::new(&picks);
    assert_eq!(r.flows().count(), 3, "one reader per distinct flow");
    let (v, missing) = block(&mut r, &inst);
    assert_eq!(v, vec![101.0, 3.0, 0.0, 0.0, 0.0]);
    assert_eq!(missing, vec![ids[2].clone()]);

    // flow 1's writer re-creates the flow under the same id: followed within STALE + RETRY
    stop1.store(true, Ordering::Relaxed);
    w1.join().unwrap();
    let stop1b = Arc::new(AtomicBool::new(false));
    let w1b = writer(inst.clone(), ids[1].clone(), 1, 2, 1, stop1b.clone());
    let mut followed = false;
    for _ in 0..80 {
        std::thread::sleep(Duration::from_millis(50));
        if block(&mut r, &inst).0.first() == Some(&1101.0) {
            followed = true;
            break;
        }
    }
    assert!(followed, "the re-created flow is read again");

    stop.store(true, Ordering::Relaxed);
    stop1b.store(true, Ordering::Relaxed);
    w0.join().unwrap();
    w1b.join().unwrap();
    drop(r);
    let _ = std::fs::remove_dir_all(&domain);
}
