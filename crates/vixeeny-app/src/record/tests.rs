// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

/// A replay save that fails leaves no empty or half-written file under the replay's name.
#[test]
fn a_failed_replay_save_leaves_no_file() {
    let dir = scratch("failed-save");
    let path = dir.join("Replays").join("Game.mp4");
    let fail = |path: &std::path::Path| -> anyhow::Result<()> {
        std::fs::write(path, b"half")?;
        anyhow::bail!("disk full")
    };
    assert!(write_replay(&path, fail).is_err());
    assert!(!path.exists());
    std::fs::write(&path, b"someone's").unwrap();
    assert!(write_replay(&path, fail).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"someone's");
    assert!(!dir.join("Replays/Game (2).mp4").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An empty folder of its own for test `name`.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vixeeny-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The buffer of a closed game, asked for while it is still written: saved under the name it was given, once
/// written.
#[test]
fn an_encoder_this_computer_lacks_gives_way_to_one_it_has() {
    use vixeeny_encode::probe::{EncoderProbe, FormatProbe};
    let registry = Registry::builtin().unwrap();
    let probe = ProbeResult {
        encoders: vec![EncoderProbe {
            id: "nvenc_h264".into(),
            adapter: Some(0),
            formats: vec![FormatProbe { depth: 8, chroma: Chroma::C420, uhd: true, hdr: false }],
            tools: None,
            max: None,
        }],
        ..ProbeResult::default()
    };
    let needs = validate::Needs { container: None, chroma: Chroma::C420, hdr: false };
    let chosen = |encoder: &str| {
        let profile = config::Video { encoder: encoder.into(), ..config::Video::default() };
        choose_encoder(&registry, &profile, Some(&probe), (1920, 1080), needs).map(|e| e.id.clone()).ok()
    };
    assert_eq!(chosen("nvenc_av1").as_deref(), Some("nvenc_h264"));
    assert_eq!(chosen("libx265").as_deref(), Some("libx265"));
    assert_eq!(chosen("no-such-encoder"), None);
}

#[test]
fn a_parked_replay_is_saved_once_written() {
    let dir = scratch("parked-saved");
    let parked = Parked::new(dir.join("parked-1.mp4"));
    let name = dir.join("Replays").join("Game 2026-12-15.mp4");
    let writer = {
        let (parked, name) = (Arc::clone(&parked), name.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::write(&parked.path, b"footage").unwrap();
            parked.finish(Some(name));
        })
    };
    assert_eq!(parked.deliver().unwrap(), name);
    writer.join().unwrap();
    assert_eq!(std::fs::read(&name).unwrap(), b"footage");
    assert_eq!(std::fs::read(parked.ready_path().unwrap()).unwrap(), b"footage");
    let temp = parked.path.clone();
    drop(parked);
    assert!(!temp.exists());
    assert!(name.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_delivery_can_retry_without_overwriting_a_later_replay() {
    let dir = scratch("parked-retry");
    let parked = Parked::new(dir.join("temp.mp4"));
    let folder = dir.join("Replays");
    std::fs::write(&folder, b"blocked").unwrap();
    std::fs::write(&parked.path, b"original").unwrap();
    let name = folder.join("Game.mp4");
    parked.finish(Some(name.clone()));
    assert!(parked.deliver().is_err());
    let prefix = parked.ready_path().unwrap();
    std::fs::remove_file(&folder).unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&name, b"later").unwrap();
    let saved = parked.deliver().unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), b"original");
    assert_eq!(std::fs::read(name).unwrap(), b"later");
    assert_eq!(std::fs::read(prefix).unwrap(), b"original");
    drop(parked);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_abandoned_writer_releases_waiters_and_cleans_up_after_the_last_reader() {
    let dir = scratch("parked-unwanted");
    let path = dir.join("temp.mp4");
    let parked = Parked::new(path.clone());
    let (tx, rx) = channel();
    tx.send(Ctl::Park(ParkWriter(parked.clone()))).unwrap();
    std::fs::write(&path, b"half").unwrap();
    drop(rx);
    assert_eq!(*parked.phase.lock().unwrap(), ParkPhase::Failed);
    assert!(parked.deliver().is_err());
    drop(parked);
    assert!(!path.exists());
    let parked = Parked::new(path.clone());
    let writer = ParkWriter(parked.clone());
    drop(parked);
    std::fs::write(&path, b"late").unwrap();
    drop(writer);
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(dir);
}

/// A wait of the loop that lasted through a sleep, the first frame after it, then a second of 60 fps: left out at
/// once, the sleep costs neither repeated frames nor the frames that follow it.
#[test]
fn a_sleep_is_left_out_before_what_woke_the_loop() {
    use vixeeny_encode::clock::{Cfr, Emit, Fps};
    const S: i64 = 1_000_000_000;
    let frame = 1_000_000_000 / 60;
    let mut clock = Cfr::new(Fps::whole(60));
    for i in 0..60 {
        clock.on_frame(i * frame);
    }
    let (began, ended) = (S, 101 * S);
    assert_eq!(slept(began, began + S / 10, false), None);
    assert_eq!(slept(began, ended, true), None, "a paused recording has nothing to leave out");
    let away = slept(began, ended, false).expect("asleep");
    // What `leave_out` tells the recording, before the frame that woke the loop.
    clock.pause(away.0);
    clock.resume(away.1);
    let emitted: Vec<Emit> = (0..60).flat_map(|i| clock.on_frame(ended + i * frame)).collect();
    let new = emitted.iter().filter(|e| matches!(e, Emit::New(_))).count();
    assert_eq!(new, 60, "the frames after the sleep are kept");
    assert!(clock.repeated < 5, "{} repeats", clock.repeated);
}

#[test]
fn a_split_of_nothing_or_of_too_much_is_read_safely() {
    assert_eq!(parse_split("size:2048"), Split::Bytes(2048 << 20));
    assert_eq!(parse_split("duration:30"), Split::Duration(Duration::from_secs(1800)));
    assert_eq!(parse_split("size:0"), Split::Off);
    assert_eq!(parse_split("duration:0"), Split::Off);
    assert_eq!(parse_split(&format!("size:{}", u64::MAX)), Split::Bytes(u64::MAX));
    assert_eq!(parse_split("off"), Split::Off);
}

#[test]
fn a_replay_save_counts_the_frames_lost_in_its_seconds() {
    let mut watcher = Watcher::new(Watch {
        folder: None,
        disk_percent: 0,
        lang: vixeeny_common::i18n::Lang::En,
        gpu_lost: Arc::new(AtomicU64::new(0)),
    });
    watcher.count(0, 0);
    assert_eq!(watcher.lost_since(0), 0);
    // 3 frames lost at 10 s, 2 more at 50 s.
    watcher.count(3, 10);
    watcher.count(5, 50);
    assert_eq!(watcher.lost_since(0), 5);
    assert_eq!(watcher.lost_since(20), 2);
    assert_eq!(watcher.lost_since(60), 0);
}

#[test]
fn a_replay_save_does_not_count_the_frames_lost_before_the_changes_it_forgot() {
    let mut watcher = Watcher::new(Watch {
        folder: None,
        disk_percent: 0,
        lang: vixeeny_common::i18n::Lang::En,
        gpu_lost: Arc::new(AtomicU64::new(0)),
    });
    // 2 frames lost before the replay was watched, then 1 each second, more often than it remembers.
    watcher.count(2, 0);
    for n in 1..=(LOSSES_KEPT as u64 + 10) {
        watcher.count(2 + n, n as i64);
    }
    // The seconds saved start before the oldest change kept: from it, not from the start.
    assert_eq!(watcher.lost_since(5), LOSSES_KEPT as u64);
    assert_eq!(watcher.lost_since(LOSSES_KEPT as i64), 10);
}

#[test]
fn the_app_ends_only_once_the_replay_files_are_written() {
    let started = std::time::Instant::now();
    let saving = super::Saving::start();
    assert!(super::saving());
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(saving);
    });
    drop(super::SavesDone);
    assert!(started.elapsed() >= std::time::Duration::from_millis(200));
    assert!(!super::saving());
    let _ = writer.join();
}

#[test]
fn a_discarded_recording_leaves_no_file() {
    let dir = std::env::temp_dir().join(format!("vixeeny-discard-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let parts = [dir.join("a.mp4"), dir.join("a (2).mp4")];
    for part in &parts {
        std::fs::write(part, b"x").unwrap();
    }
    // A part that is already gone counts as deleted.
    let files = [parts[0].clone(), parts[1].clone(), dir.join("missing.mp4")];
    assert_eq!(discard_files(&files), 0);
    assert!(parts.iter().all(|p| !p.exists()));
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn queued_slot_caps_backlog_and_releases_on_drop() {
    let queued = Arc::new(AtomicUsize::new(0));
    let first = QueuedSlot::try_acquire(&queued, 2).expect("slot 1");
    let second = QueuedSlot::try_acquire(&queued, 2).expect("slot 2");
    assert!(QueuedSlot::try_acquire(&queued, 2).is_none(), "full at limit");
    drop(first);
    let third = QueuedSlot::try_acquire(&queued, 2).expect("slot freed");
    drop((second, third));
    assert_eq!(queued.load(Ordering::Acquire), 0);
}

#[test]
fn drain_controls_coalesces_target_churn_and_preserves_save_before_stop() {
    let (tx, rx) = channel();
    tx.send(Ctl::Screen(true)).unwrap();
    tx.send(Ctl::Screen(false)).unwrap();
    tx.send(Ctl::Window(vixeeny_platform::WindowId(1))).unwrap();
    tx.send(Ctl::Window(vixeeny_platform::WindowId(2))).unwrap();
    tx.send(Ctl::Save(false)).unwrap();
    tx.send(Ctl::Save(true)).unwrap();
    tx.send(Ctl::Stop).unwrap();
    assert_eq!(
        drain_controls(&rx),
        DrainedCtl {
            stop: true,
            save: Some(true),
            toggle_pause: false,
            screen: Some(false),
            window: Some(vixeeny_platform::WindowId(2)),
            park: None,
        }
    );
}
