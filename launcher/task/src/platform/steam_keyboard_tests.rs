use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

fn field(id: i32, mode: i32) -> Field {
    Field {
        id,
        rect: Rect::new(41.2, 87.6, 300., 44.),
        mode,
    }
}
fn gesture(id: Option<i32>) -> Gesture {
    Gesture {
        id,
        x: 92.,
        y: 100.,
    }
}

#[test]
fn steam_keyboard_accepts_only_current_editable_geometry_and_bounded_modes() {
    let now = Instant::now();
    let mut owner = Owner::default();
    let first = owner.begin(gesture(Some(1010)), now).unwrap();
    let second = owner.begin(gesture(Some(1010)), now).unwrap();
    assert!(owner.take_offer(first, field(1010, 0), now).is_none());
    assert!(owner.take_offer(second, field(1011, 0), now).is_none());
    assert!(owner.take_offer(second, field(1010, 5), now).is_none());
    assert_eq!(
        owner.take_offer(second, field(1010, 0), now).unwrap(),
        "steam://open/keyboard?XPosition=41&YPosition=88&Width=300&Height=44&Mode=0"
    );
    assert!(owner.take_offer(second, field(1010, 0), now).is_none());
    let stale = owner.begin(gesture(None), now).unwrap();
    assert!(owner
        .take_offer(
            stale,
            field(1010, 0),
            now + PROBE_TTL + Duration::from_millis(1)
        )
        .is_none());
    let wrong_point = owner
        .begin(
            Gesture {
                id: None,
                x: 4.,
                y: 5.,
            },
            now,
        )
        .unwrap();
    assert!(owner.take_offer(wrong_point, field(1010, 0), now).is_none());
    let touch = owner.begin(gesture(None), now).unwrap();
    assert!(owner
        .take_offer(touch, field(6173, 3), now)
        .unwrap()
        .ends_with("&Mode=3"));
    assert!(Field {
        id: 1010,
        rect: Rect::new(f32::NEG_INFINITY, 0., 1., 1.),
        mode: 0
    }
    .url()
    .is_none());
    assert!(Field {
        id: 1010,
        rect: Rect::new(0., 0., 0., 20.),
        mode: 0
    }
    .url()
    .is_none());
}

#[test]
fn steam_keyboard_runs_only_fixed_arguments_and_releases_failure_or_timeout() {
    let slot = tempfile::Builder::new()
        .prefix("steam-keyboard-fixture-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let fixture = slot.path().join("steam-fixture");
    let output = slot.path().join("arguments");
    fs::write(
        &fixture,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            output.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let now = Instant::now();
    let mut owner = Owner::default();
    let token = owner.begin(gesture(None), now).unwrap();
    let target = fixture.clone();
    assert!(
        owner.offer_with(token, field(8820, 1), now, move |url| run_command(
            &target,
            &url,
            Duration::from_secs(1)
        ))
    );
    assert!(owner.begin(gesture(None), now).is_none());
    let await_worker = |owner: &mut Owner| {
        let deadline = Instant::now() + Duration::from_secs(4);
        while owner.worker.is_some() {
            assert!(Instant::now() < deadline);
            owner.poll();
            thread::sleep(Duration::from_millis(5));
        }
    };
    await_worker(&mut owner);
    assert_eq!(
        fs::read_to_string(&output).unwrap(),
        "-ifrunning\nsteam://open/keyboard?XPosition=41&YPosition=88&Width=300&Height=44&Mode=1\n"
    );
    assert_eq!(owner.field(), Some(8820));
    assert!(!owner.leave_field(1010));
    assert!(owner
        .begin(gesture(None), now + Duration::from_millis(499))
        .is_none());
    fs::write(&fixture, b"#!/bin/sh\nexit 4\n").unwrap();
    let later = now + COOLDOWN;
    let refused = owner.begin(gesture(None), later).unwrap();
    let target = fixture.clone();
    assert!(
        owner.offer_with(refused, field(1010, 0), later, move |url| run_command(
            &target,
            &url,
            Duration::from_secs(1)
        ))
    );
    assert_eq!(owner.field(), Some(1010));
    assert!(!owner.leave_field(8820));
    await_worker(&mut owner);
    assert_eq!(owner.field(), None);
    fs::write(&fixture, b"#!/bin/sh\nexec /usr/bin/sleep 5\n").unwrap();
    let url = field(1010, 0).url().unwrap();
    assert_eq!(
        run_command(&fixture, &url, Duration::from_millis(70))
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
}
