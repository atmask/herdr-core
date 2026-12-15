use super::*;
use crate::wire;
use std::cell::Cell;

thread_local! {
    pub(super) static PAINTS: Cell<usize> = const { Cell::new(0) };
}

#[test]
fn resize_drags_serialize_nothing_without_observers_and_only_latest_when_stalled() {
    let root = crate::test_tmp().join(format!("hc-resize-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.screens.insert(id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
        id
    };
    let leader = Arc::new(Conn::default());
    let request = |observe, resize_notifications| AttachRequest {
        observe,
        resize_notifications,
        history: 0,
        size: (80, 24),
        display: Display::default(),
        resumed: false,
    };
    let channel = core.attach(&leader, id, request(false, false)).unwrap();
    PAINTS.set(0);
    for cols in 81..100 {
        core.viewer_resize(&leader, channel, cols, 24);
    }
    assert_eq!(PAINTS.get(), 0, "desktop-only drags must not serialize paints");
    let observer = Arc::new(Conn::default());
    let observed = core.attach(&observer, id, request(true, true)).unwrap();
    observer.with(|out| {
        out.resume(observed);
        out.data(observed, &vec![b'x'; wire::WINDOW]);
        while out.next_frame().is_some() {}
    });
    PAINTS.set(0);
    for cols in 100..200 {
        core.viewer_resize(&leader, channel, cols, 24);
        core.prepare_repaints(&observer);
    }
    assert_eq!(PAINTS.get(), 0, "no serialization while credit stalled");
    observer.with(|out| {
        assert_eq!(out.queued(observed), 0, "no obsolete paints accumulated");
        assert!(out.next_frame().is_none());
        out.credit(observed, wire::WINDOW);
    });
    core.prepare_repaints(&observer);
    assert_eq!(PAINTS.get(), 1);
    observer.with(|out| {
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::RESIZE);
        assert_eq!(&frame[wire::HEADER..], &[199, 0, 24, 0]);
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::DATA);
        assert_eq!(frame[wire::HEADER], 0x18, "cancel a partial old-grid sequence");
    });
    core.prepare_repaints(&observer);
    assert_eq!(PAINTS.get(), 1, "unchanged grid is not repainted twice");
    // Exit before the writer next wakes must still deliver the final screen.
    core.viewer_resize(&leader, channel, 200, 24);
    core.record_finish(&mut core.lock(), id, proto::Exit { code: Some(0), signal: None }, "exited");
    observer.with(|out| {
        let size = out.next_frame().expect("final resize");
        assert_eq!(size[4], wire::RESIZE);
        assert_eq!(&size[wire::HEADER..], &[200, 0, 24, 0]);
        assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::CLOSE {
                break;
            }
        }
    });
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_typing_viewer_hears_the_size_another_viewer_sets_but_not_its_own() {
    let root = crate::test_tmp().join(format!("hc-typing-resize-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.screens.insert(id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
        id
    };
    let request = |size| AttachRequest {
        observe: false,
        resize_notifications: true,
        history: 0,
        size,
        display: Display::default(),
        resumed: false,
    };
    let desk = Arc::new(Conn::default());
    let at_desk = core.attach(&desk, id, request((160, 40))).unwrap();
    desk.with(|out| {
        out.resume(at_desk);
        // Its own size on attach, then the first paint.
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::RESIZE);
        assert_eq!(&frame[wire::HEADER..], &[160, 0, 40, 0]);
        assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
        assert!(out.next_frame().is_none());
    });
    // The desk's own drags tell it nothing and paint nothing.
    PAINTS.set(0);
    for cols in 161..170 {
        core.viewer_resize(&desk, at_desk, cols, 40);
        core.prepare_repaints(&desk);
    }
    assert_eq!(PAINTS.get(), 0, "a viewer's own resizes don't repaint it");
    desk.with(|out| assert!(out.next_frame().is_none(), "no RESIZE for a size the viewer set itself"));
    // A phone attaches, smaller: the terminal follows it, and the desk is told and repainted.
    let phone = Arc::new(Conn::default());
    let on_phone = core.attach(&phone, id, request((50, 20))).unwrap();
    let size_of = |id: u32| {
        let st = core.lock();
        let t = &st.reg.terminals[&id];
        (t.cols, t.rows)
    };
    assert_eq!(size_of(id), (50, 20));
    core.prepare_repaints(&desk);
    desk.with(|out| {
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::RESIZE);
        assert_eq!(&frame[wire::HEADER..], &[50, 0, 20, 0]);
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::DATA);
        assert_eq!(frame[wire::HEADER], 0x18, "a repaint for the new grid");
    });
    phone.with(|out| {
        out.resume(on_phone);
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::RESIZE, "the phone's attach reply carries its own size");
        assert_eq!(&frame[wire::HEADER..], &[50, 0, 20, 0]);
        assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
        assert!(out.next_frame().is_none(), "nothing more for the viewer whose size it is");
    });
    // The phone leaves: the terminal is back at the desk's size, and the
    // desk, which didn't do anything, is told so.
    core.detach(&phone, Some(on_phone));
    assert_eq!(size_of(id), (169, 40));
    core.prepare_repaints(&desk);
    desk.with(|out| {
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::RESIZE);
        assert_eq!(&frame[wire::HEADER..], &[169, 0, 40, 0]);
        assert_eq!(out.next_frame().unwrap()[4], wire::DATA, "a repaint for its own grid again");
    });
    // A phone again, then typing at the desk takes the size back; the phone
    // hears that, the desk doesn't (it set it).
    let phone = Arc::new(Conn::default());
    let on_phone = core.attach(&phone, id, request((50, 20))).unwrap();
    assert_eq!(size_of(id), (50, 20));
    core.prepare_repaints(&desk);
    desk.with(|out| while out.next_frame().is_some() {});
    phone.with(|out| out.resume(on_phone));
    core.viewer_input(&desk, at_desk, b"x", false);
    assert_eq!(size_of(id), (169, 40));
    core.prepare_repaints(&phone);
    phone.with(|out| {
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::RESIZE && frame[wire::HEADER..] == [169, 0, 40, 0] {
                assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
                return;
            }
        }
        panic!("the phone wasn't told the desk's size");
    });
    core.prepare_repaints(&desk);
    desk.with(|out| assert!(out.next_frame().is_none(), "the desk set that size: nothing to tell it"));
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_writer_with_no_repaint_waiting_does_not_wait_for_the_state_lock() {
    let root = crate::test_tmp().join(format!("hc-repaint-lock-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let viewer = Arc::new(Conn::default());
    // Stands in for output being parsed.
    let parsing = core.lock();
    let (done, prepared) = std::sync::mpsc::channel();
    let c = core.clone();
    let writer = std::thread::spawn(move || {
        c.prepare_repaints(&viewer);
        done.send(()).unwrap();
    });
    let waited = prepared.recv_timeout(std::time::Duration::from_secs(2));
    drop(parsing);
    writer.join().unwrap();
    assert_eq!(waited, Ok(()));
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_attach_with_more_history_than_a_stream_queues_sends_what_fits() {
    let root = crate::test_tmp().join(format!("hc-history-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 120, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        let mut screen = ghostty_vt::Terminal::new(120, 24, 64 << 20);
        // Styled history, many times what a stream queues once painted.
        for i in 0..50_000 {
            let words: String = (0..12).map(|k| format!("\x1b[1;3{}m{k:02}w\x1b[0m ", (i + k) % 8)).collect();
            screen.write(format!("line {i:05} {words}\r\n").as_bytes());
        }
        screen.write(b"the prompt");
        st.screens.insert(id, screen);
        id
    };
    let viewer = Arc::new(Conn::default());
    let request = AttachRequest {
        observe: false,
        resize_notifications: false,
        history: 100_000,
        size: (120, 24),
        display: Display::default(),
        resumed: false,
    };
    let channel = core.attach(&viewer, id, request).unwrap();
    let mut shown = ghostty_vt::Terminal::new(120, 24, 64 << 20);
    viewer.with(|out| {
        let queued = out.queued(channel);
        assert!(queued > wire::MAX_PENDING / 2 && queued <= wire::MAX_PENDING, "{queued}");
        out.resume(channel);
        out.credit(channel, usize::MAX / 2);
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::DATA {
                shown.write(&frame[wire::HEADER..]);
            }
        }
    });
    let text = shown.plain_text();
    assert!(text.contains("line 49999") && text.ends_with("the prompt"), "the screen");
    assert!(text.contains("line 49000") && !text.contains("line 00000"), "the latest history that fits");
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}
