use super::*;
use crate::native_overlay::{wait_frame, Action, Chat, DisplayCapability, PartyPanel, Worker};
use x11rb::protocol::xtest::ConnectionExt as _;

#[test]
fn guide_x11_local_displays_and_monitor_bounds() {
    for name in [":0", "unix:42.1", ":12.0"] {
        assert!(local_name(name), "{name}");
    }
    for name in [
        "",
        ":",
        "::0",
        "localhost:1",
        "tcp/other:12",
        "unix:0.2.5",
        ":.0",
    ] {
        assert!(!local_name(name), "{name}");
    }
    let output = Monitor {
        x: -1280,
        y: 40,
        w: 1280,
        h: 800,
    };
    assert!(output.contains(-1, 100));
    assert!(!output.contains(0, 100));
    assert_eq!(output.box_for(Side::Left, false), (-1256, 64, 328, 433));
    assert_eq!(output.box_for(Side::Right, true), (-784, 64, 760, 433));
    assert_eq!(
        Monitor {
            x: 0,
            y: 0,
            w: 380,
            h: 460
        }
        .box_for(Side::Right, true),
        (24, 24, 332, 412)
    );
}

#[test]
#[ignore = "requires an isolated X11 or XWayland server; never run against the active desktop"]
fn guide_x11_real_surface_pointer_chat_escape_and_focus_restore() {
    assert_eq!(
        std::env::var("NEXUS_PRIVATE_GUIDE_X11_TEST").as_deref(),
        Ok("yes")
    );
    let name = display_name().unwrap();
    assert!(probe(&name));
    let (c, index) = x11rb::connect(Some(&name)).unwrap();
    let screen = &c.setup().roots[index];
    let root = screen.root;
    let game = c.generate_id().unwrap();
    c.create_window(
        COPY_FROM_PARENT as u8,
        game,
        root,
        0,
        0,
        800,
        600,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &xproto::CreateWindowAux::new().override_redirect(1),
    )
    .unwrap()
    .check()
    .unwrap();
    c.map_window(game).unwrap().check().unwrap();
    c.set_input_focus(xproto::InputFocus::PARENT, game, CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    let panel = Panel {
        chat: Some(Chat {
            token: 31,
            name: "Inert friend".into(),
            ..Chat::default()
        }),
        party: PartyPanel {
            available: true,
            title: "Party".into(),
            ..PartyPanel::default()
        },
        ..Panel::default()
    };
    let worker = Worker::start_on(panel, Side::Right, DisplayCapability::X11Ready, None).unwrap();
    wait_frame(&worker, 1).unwrap();
    let guide = c.get_input_focus().unwrap().reply().unwrap().focus;
    assert_ne!(guide, game);
    assert_ne!(guide, root);
    let name = c
        .get_property(
            false,
            guide,
            xproto::AtomEnum::WM_NAME,
            xproto::AtomEnum::STRING,
            0,
            16,
        )
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(name.value, b"Nexus Overlay");
    let shape = c
        .shape_get_rectangles(guide, shape::SK::INPUT)
        .unwrap()
        .reply()
        .unwrap();
    let before = c.get_geometry(guide).unwrap().reply().unwrap();
    let drag_x = before.x + (i16::try_from(before.width).unwrap() - 344) / 2 + 16;
    let drag_y = before.y + 20;
    for (event, key, x, y) in [
        (xproto::MOTION_NOTIFY_EVENT, 0, drag_x, drag_y),
        (xproto::BUTTON_PRESS_EVENT, 1, drag_x, drag_y),
        (xproto::MOTION_NOTIFY_EVENT, 0, drag_x - 14, drag_y + 15),
        (xproto::BUTTON_RELEASE_EVENT, 1, drag_x - 14, drag_y + 15),
    ] {
        c.xtest_fake_input(event, key, CURRENT_TIME, root, x, y, 0)
            .unwrap()
            .check()
            .unwrap();
        std::thread::sleep(Duration::from_millis(80));
    }
    let until = Instant::now() + Duration::from_secs(2);
    let geo = loop {
        let geo = c.get_geometry(guide).unwrap().reply().unwrap();
        if geo.y == before.y + 15 && geo.x == before.x - 14 {
            break geo;
        }
        assert!(
            Instant::now() < until,
            "drag: before ({},{}), found ({},{}), expected ({},{})",
            before.x,
            before.y,
            geo.x,
            geo.y,
            before.x - 14,
            before.y + 15
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        worker.actions().is_empty(),
        "drag never invokes a tab or sends a social action"
    );
    assert_eq!((geo.width, geo.height), (760, 433));
    assert!(
        shape.rectangles.len() > 1,
        "The UI, not the whole surface, gets clicks"
    );
    let click = |x: i16, y: i16| {
        for (event, key) in [
            (xproto::MOTION_NOTIFY_EVENT, 0),
            (xproto::BUTTON_PRESS_EVENT, 1),
            (xproto::BUTTON_RELEASE_EVENT, 1),
        ] {
            c.xtest_fake_input(event, key, CURRENT_TIME, root, geo.x + x, geo.y + y, 0)
                .unwrap()
                .check()
                .unwrap();
        }
    };
    let keymap = Keymap::load(&c).unwrap();
    let key = |sym: u32, release: bool| {
        let key = keymap
            .symbols
            .chunks(keymap.stride)
            .position(|row| row[0] == sym)
            .unwrap() as u8
            + keymap.first;
        c.xtest_fake_input(
            if release {
                xproto::KEY_RELEASE_EVENT
            } else {
                xproto::KEY_PRESS_EVENT
            },
            key,
            CURRENT_TIME,
            root,
            0,
            0,
            0,
        )
        .unwrap()
        .check()
        .unwrap();
    };
    let symbol = xkbcommon_dl::keysyms::a;
    key(symbol, false);
    key(symbol, true);
    click(62, 401);
    // Wait for the rendered composer transition before sending its keyboard input.
    let until = Instant::now() + Duration::from_secs(2);
    while worker.frames() < 2 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    key(symbol, false);
    key(symbol, true);
    key(xkbcommon_dl::keysyms::Return, false);
    key(xkbcommon_dl::keysyms::Return, true);
    let until = Instant::now() + Duration::from_secs(2);
    let action = loop {
        if let Some(action) = worker.actions().pop_front() {
            break action;
        }
        assert!(
            Instant::now() < until,
            "No action from the real X11 composer"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(action, Action::Send(31, "a".into()));
    key(xkbcommon_dl::keysyms::Escape, false);
    std::thread::sleep(Duration::from_millis(70));
    assert!(worker.mapped(), "Escape must not dismiss before key-up");
    key(xkbcommon_dl::keysyms::Escape, true);
    let until = Instant::now() + Duration::from_secs(2);
    while !worker.finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(worker.finished());
    worker.reap().unwrap();
    assert_eq!(c.get_input_focus().unwrap().reply().unwrap().focus, game);
    assert!(c.get_window_attributes(guide).unwrap().reply().is_err());
    c.destroy_window(game).unwrap().check().unwrap();
    eprintln!("[x11-guide] real shaped window, click, focused composer, exact send, Escape release and focus restored");
}

#[test]
#[ignore = "only on an isolated X11 fixture display"]
fn guide_x11_notice_is_passive() {
    assert_eq!(
        std::env::var("NEXUS_PRIVATE_GUIDE_X11_TEST").as_deref(),
        Ok("yes")
    );
    let name = display_name().unwrap();
    let (c, index) = x11rb::connect(Some(&name)).unwrap();
    let screen = &c.setup().roots[index];
    let root = screen.root;
    let game = inert_output_window(
        &c,
        screen,
        Monitor {
            x: 0,
            y: 0,
            w: u32::from(screen.width_in_pixels),
            h: u32::from(screen.height_in_pixels),
        },
    );
    c.change_window_attributes(
        game,
        &xproto::ChangeWindowAttributesAux::new().event_mask(xproto::EventMask::BUTTON_PRESS),
    )
    .unwrap()
    .check()
    .unwrap();
    c.set_input_focus(xproto::InputFocus::PARENT, game, CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    let toast = super::super::NoticeWorker::start(
        super::super::Notice {
            kind: super::super::NoticeKind::Invitation,
            title: "Fixture toast".into(),
            body: "Input is transparent".into(),
            avatar: None,
        },
        DisplayCapability::X11Ready,
        None,
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while !toast.presented() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(c.get_input_focus().unwrap().reply().unwrap().focus, game);
    let card = c
        .query_tree(root)
        .unwrap()
        .reply()
        .unwrap()
        .children
        .into_iter()
        .find(|&win| {
            c.get_property(
                false,
                win,
                xproto::AtomEnum::WM_NAME,
                xproto::AtomEnum::STRING,
                0,
                8,
            )
            .unwrap()
            .reply()
            .is_ok_and(|name| name.value == b"Nexus Game Notification")
        })
        .unwrap();
    let geo = c.get_geometry(card).unwrap().reply().unwrap();
    assert!(c
        .shape_get_rectangles(card, shape::SK::INPUT)
        .unwrap()
        .reply()
        .unwrap()
        .rectangles
        .is_empty());
    for (event, key) in [
        (xproto::MOTION_NOTIFY_EVENT, 0),
        (xproto::BUTTON_PRESS_EVENT, 1),
        (xproto::BUTTON_RELEASE_EVENT, 1),
    ] {
        c.xtest_fake_input(event, key, CURRENT_TIME, root, geo.x + 15, geo.y + 15, 0)
            .unwrap()
            .check()
            .unwrap();
    }
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        if matches!(c.poll_for_event().unwrap(),Some(Event::ButtonPress(e))if e.event==game) {
            break;
        }
        assert!(
            Instant::now() < until,
            "Toast must let clicks through to the game"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    toast.stop();
    toast.reap().unwrap();
    assert!(c.get_geometry(card).unwrap().reply().is_err());
}

fn inert_output_window(c: &X, screen: &xproto::Screen, bounds: Monitor) -> u32 {
    let id = c.generate_id().unwrap();
    c.create_window(
        COPY_FROM_PARENT as u8,
        id,
        screen.root,
        bounds.x as i16,
        bounds.y as i16,
        bounds.w as u16,
        bounds.h as u16,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &xproto::CreateWindowAux::new().override_redirect(1),
    )
    .unwrap()
    .check()
    .unwrap();
    c.map_window(id).unwrap().check().unwrap();
    id
}

#[test]
#[ignore = "fixture helper: only called by the private two-output test"]
fn guide_game_output_fixture_window() {
    assert_eq!(
        std::env::var("NEXUS_PRIVATE_GUIDE_X11_TEST").as_deref(),
        Ok("yes")
    );
    let path = std::env::var_os("NEXUS_GUIDE_FIXTURE_READY").unwrap();
    let name = display_name().unwrap();
    let (c, index) = x11rb::connect(Some(&name)).unwrap();
    let screen = &c.setup().roots[index];
    let outputs = outputs(&c, screen.root);
    let x: i32 = std::env::var("NEXUS_GUIDE_FIXTURE_X")
        .unwrap()
        .parse()
        .unwrap();
    let target = outputs
        .iter()
        .find(|output| output.bounds.x == x)
        .unwrap()
        .bounds;
    let _id = inert_output_window(
        &c,
        screen,
        Monitor {
            x: target.x + 40,
            y: target.y + 40,
            w: 500,
            h: 440,
        },
    );
    std::fs::write(path, b"mapped").unwrap();
    let mut byte = [0];
    let _ = std::io::Read::read(&mut std::io::stdin(), &mut byte);
}

#[test]
#[ignore = "requires a private two-output XWayland server, never the active desktop"]
fn guide_game_output_xres_rejects_forged_pid_and_locks_the_other_monitor() {
    use std::{
        os::unix::process::CommandExt,
        process::{Child, Command, Stdio},
    };
    struct Clean(Child);
    impl Drop for Clean {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    assert_eq!(
        std::env::var("NEXUS_PRIVATE_GUIDE_X11_TEST").as_deref(),
        Ok("yes")
    );
    let name = display_name().unwrap();
    let (c, index) = x11rb::connect(Some(&name)).unwrap();
    let screen = &c.setup().roots[index];
    let available = outputs(&c, screen.root);
    assert_eq!(available.len(), 2);
    let fallback = monitor(&c, screen, None);
    let target = available
        .iter()
        .find(|output| output.bounds != fallback)
        .unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let ready = fixture.path().join("ready");
    let mut child = Clean(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "native_overlay::x11::tests::guide_game_output_fixture_window",
            ])
            .env("NEXUS_GUIDE_FIXTURE_READY", &ready)
            .env("NEXUS_GUIDE_FIXTURE_X", target.bounds.x.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let process = GuideProcess::capture(child.0.id()).unwrap();
    let fake = inert_output_window(
        &c,
        screen,
        Monitor {
            x: fallback.x + 20,
            y: fallback.y + 20,
            w: 950,
            h: 710,
        },
    );
    let wm_pid = c
        .intern_atom(false, b"_NET_WM_PID")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    use x11rb::wrapper::ConnectionExt as _;
    c.change_property32(
        xproto::PropMode::REPLACE,
        fake,
        wm_pid,
        xproto::AtomEnum::CARDINAL,
        &[child.0.id()],
    )
    .unwrap()
    .check()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready.is_file() {
        assert!(Instant::now() < deadline, "Fixture game did not map");
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(monitor(&c, screen, None), fallback);
    assert_eq!(monitor(&c, screen, Some(process)), target.bounds);
    let x_name = game_output_name(process).expect("Live XRes hint on private XWayland");
    assert_eq!(
        x_name,
        String::from_utf8(c.get_atom_name(target.atom).unwrap().reply().unwrap().name).unwrap()
    );
    let mut registry = super::super::display::Registry::current().unwrap();
    let active = super::super::wayland_output(&mut registry, None)
        .unwrap()
        .expect("virtual KWin active output");
    let exact = registry
        .output(Some(&x_name))
        .unwrap()
        .expect("matching Xwayland and Wayland output names");
    assert_eq!(
        super::super::wayland_output(&mut registry, Some(process))
            .unwrap()
            .unwrap()
            .0,
        exact.0
    );
    drop(child.0.stdin.take());
    assert!(child.0.wait().unwrap().success());
    assert_eq!(monitor(&c, screen, Some(process)), fallback);
    assert_eq!(
        super::super::wayland_output(&mut registry, Some(process))
            .unwrap()
            .unwrap()
            .0,
        active.0
    );
    c.destroy_window(fake).unwrap().check().unwrap();
    eprintln!("[guide-game-output] exact XRes target and Wayland connector; X11 ignores larger foreign window with forged PID, both backends fall back after exit; distinct from active Wayland output: {}", active.0 != exact.0);
}
