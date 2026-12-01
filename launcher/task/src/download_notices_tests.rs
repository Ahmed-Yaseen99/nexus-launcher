use super::*;
use futures_util::StreamExt;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use zbus::{
    connection::Builder,
    message::Type,
    zvariant::{OwnedValue, Value as BusValue},
    MessageStream,
};

fn row(id: &str, kind: &str, name: &str, status: &str) -> Value {
    json!({"id":id,"kind":kind,"title":name,"status":status,"destination":"/private/never-export"})
}

#[test]
fn download_notice_frames_only_announce_new_durable_owned_success() {
    let mut addon = row("fixture-AAA000000001", "content", "Add-on", "completed");
    addon["gameId"] = "fixture".into();
    addon["productId"] = "AAA000000001".into();
    let mut foreign = addon.clone();
    foreign["id"] = "foreign-addon".into();
    let mut prior = row(
        "fixture-AAA000000002",
        "content",
        "Earlier add-on",
        "completed",
    );
    prior["gameId"] = "fixture".into();
    prior["productId"] = "AAA000000002".into();
    let before = [prior.clone()];
    let terminal = row("fixture", "install", "Fixture", "completed");
    let rows = [
        terminal.clone(),
        addon,
        foreign,
        prior,
        row("other", "update", "Unrelated", "completed"),
        row("unfinished", "install", "Interrupted", "paused"),
    ];
    let mut desktop = Desktop::default();
    let lang = Lang::new("en");
    let notices = Owned::capture("fixture", &before).finish(&rows, &terminal);
    assert_eq!(notices.len(), 2);
    for (index, wanted) in ["Download complete", "Content download complete"]
        .iter()
        .enumerate()
    {
        let frame =
            crate::wire::encode_frame(&event(index as u64 + 1, notices[index].clone()), 4096)
                .unwrap();
        let message = crate::wire::read_frame(&mut frame.as_slice(), 4096).unwrap();
        assert_eq!(message["name"], EVENT);
        assert_eq!(message["target"], "main");
        assert!(!message.to_string().contains("/private/"));
        let (title, _) = desktop.format(&message["data"], &lang).unwrap();
        assert_eq!(title, *wanted);
        assert!(desktop.format(&message["data"], &lang).is_none());
    }
    for status in ["failed", "cancelled", "running"] {
        assert!(Owned::capture("fixture", &[])
            .finish(
                std::slice::from_ref(&terminal),
                &row("fixture", "install", "Fixture", status)
            )
            .is_empty());
    }
    assert!(Owned::capture("fixture", std::slice::from_ref(&terminal))
        .finish(std::slice::from_ref(&terminal), &terminal)
        .is_empty());
    assert!(Owned::capture("fixture", &[])
        .finish(&[], &terminal)
        .is_empty());
    assert!(desktop
        .format(
            &json!({"id":"not-a-path/1","title":"a","kind":"install"}),
            &lang
        )
        .is_none());
    assert_eq!(
        desktop.format(
            &json!({"id":"update","title":"Inert title","kind":"update"}),
            &lang
        ),
        Some((
            "Game update complete".into(),
            "Inert title has finished downloading.".into()
        ))
    );
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn download_notice_reaches_real_portal_worker_without_replacing_same_title() {
    check_portal(false);
}

#[test]
fn invite_and_cloud_notice_portal_activates_only_the_matching_owned_action() {
    check_portal(true);
}

fn check_portal(cloud: bool) {
    let slot = tempfile::Builder::new()
        .prefix("download-notice-bus-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let address_arg = format!("--address=unix:path={}/bus", slot.path().display());
    let mut daemon = OwnedChild(
        Command::new("/usr/bin/dbus-daemon")
            .env_clear()
            .args(["--session", "--nofork", "--print-address=1", &address_arg])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    assert!(address.starts_with("unix:path="));
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        tokio::time::timeout(Duration::from_secs(10),async {
            let server=Builder::address(address.trim()).unwrap().build().await.unwrap();
            server.request_name("org.freedesktop.portal.Desktop").await.unwrap();
            let mut stream=MessageStream::from(&server);
            let mut client=OwnedChild(Command::new(std::env::current_exe().unwrap()).env_clear().env("DBUS_SESSION_BUS_ADDRESS",address.trim())
                .env("NEXUS_NOTIFICATION_BUS_FIXTURE",if cloud {"cloud"}else{"downloads"}).args(["--exact","download_notices::tests::download_notice_private_client","--nocapture"])
                .spawn().unwrap());
            let mut received=HashSet::new();
            let (mut normal_key,mut cloud_key,mut invite_key)=(String::new(),String::new(),String::new());
            while received.len()<if cloud{4}else{2} {
                let msg=stream.next().await.unwrap().unwrap();
                if msg.message_type()!=Type::MethodCall {continue;}
                let header=msg.header();assert_eq!(header.path().unwrap().as_str(),"/org/freedesktop/portal/desktop");
                match header.member().unwrap().as_str() {
                    "Get"=>{server.reply(&header,&BusValue::from(1u32)).await.unwrap();}
                    "GetAll"=>{server.reply(&header,&std::collections::HashMap::from([("version",BusValue::from(1u32))])).await.unwrap();}
                    "AddNotification"=>{
                        assert_eq!(header.interface().unwrap().as_str(),"org.freedesktop.portal.Notification");
                        let (id,fields):(String,std::collections::HashMap<String,OwnedValue>)=msg.body().deserialize().unwrap();
                        assert!(id.starts_with("nexus-")&&received.insert(id.clone()));
                        let title=<&str>::try_from(&fields["title"]).unwrap();
                        let body=<&str>::try_from(&fields["body"]).unwrap();
                        let priority=<&str>::try_from(&fields["priority"]).unwrap();
                        if cloud && received.len()==3 {
                            cloud_key=id;
                            assert_eq!(title,"Cloud saves need attention");
                            assert_eq!(body,"Inert title: Keep your local saves.");
                            assert_eq!(priority,"urgent");
                            assert_eq!(<&str>::try_from(&fields["default-action"]).unwrap(),"show-launcher");
                        } else if cloud && received.len()==4 {
                            invite_key=id;
                            assert_eq!(title,"Game invitation");
                            assert_eq!(body,"Fixture player invited you to Fixture game. Open Friends to accept.");
                            assert_eq!(priority,"normal");
                            assert_eq!(<&str>::try_from(&fields["default-action"]).unwrap(),"open-friends");
                            assert!(!fields.contains_key("default-action-target"));
                        } else {
                            normal_key=id;
                            assert_eq!(title,"Download complete");
                            assert_eq!(body,"Inert title has finished downloading.");
                            assert_eq!(priority,"normal");
                            assert!(!fields.contains_key("default-action"));
                        }
                        server.reply(&header,&()).await.unwrap();
                    }
                    method=>panic!("unexpected portal method {method}"),
                }
            }
            if cloud {
                let foreign=Builder::address(address.trim()).unwrap().build().await.unwrap();
                for (sender,key,action) in [(&foreign,cloud_key.as_str(),"show-launcher"),(&foreign,&invite_key,"open-friends"),(&server,"unowned-id","show-launcher"),(&server,&normal_key,"show-launcher"),(&server,&cloud_key,"open-friends"),(&server,&invite_key,"show-launcher")] {
                    emit_action(sender,key,action).await;
                }
                // The helper runs in the same private profile; use a fixture-only
                // sentinel to split the negative window from the genuine click.
                let ready=slot.path().join("negative-window-passed");
                while !ready.exists() {
                    assert!(client.0.try_wait().unwrap().is_none(), "Unexpected notification activation");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                emit_action(&server,&cloud_key,"show-launcher").await;
                emit_action(&server,&invite_key,"open-friends").await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                emit_action(&server,&cloud_key,"show-launcher").await;
                emit_action(&server,&invite_key,"open-friends").await;
                eprintln!("[private-notification-bus] urgent-cloud=true normal-invite=true exact-action=true distinct-typed-destinations=true rejects-foreign-sender-id-and-cross-kind-action=true one-shot=true");
            }
            loop {
                if let Some(exit)=client.0.try_wait().unwrap(){assert!(exit.success());break;}
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            eprintln!("[private-notification-bus] owned-client=true two-adds=true distinct-ids=true normal-priority=true no-extra-click-action=true");
        }).await.unwrap();
    });
}

async fn emit_action(sender: &zbus::Connection, id: &str, action: &str) {
    sender
        .emit_signal(
            None::<&str>,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Notification",
            "ActionInvoked",
            &(id, action, Vec::<BusValue>::new()),
        )
        .await
        .unwrap();
}

#[test]
fn download_notice_private_client() {
    // The parent test supplies only its isolated socket. Don't open the user's portal.
    let cloud = match std::env::var("NEXUS_NOTIFICATION_BUS_FIXTURE").as_deref() {
        Ok("cloud") => true,
        Ok("downloads") => false,
        _ => return,
    };
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
    assert!(address.starts_with(concat!(
        "unix:path=",
        env!("CARGO_MANIFEST_DIR"),
        "/private/rust-profiles/download-notice-bus-"
    )));
    let worker = crate::platform::notifications::Notifications::start();
    let mut ids = HashSet::new();
    let mut desktop = Desktop::default();
    for id in ["inert-a", "inert-b"] {
        let persisted = row(id, "install", "Inert title", "completed");
        let notices = Owned::capture(id, &[]).finish(std::slice::from_ref(&persisted), &persisted);
        let (title, body) = desktop.format(&notices[0], &Lang::new("en")).unwrap();
        ids.insert(worker.notify(&title, &body).unwrap());
    }
    let mut invite_request = None;
    if cloud {
        ids.insert(
            worker
                .cloud_warning(
                    "Cloud saves need attention",
                    "Inert title: Keep your local saves.",
                )
                .unwrap(),
        );
        let request = worker
            .game_invite(
                "Game invitation",
                "Fixture player invited you to Fixture game. Open Friends to accept.",
            )
            .unwrap();
        ids.insert(request);
        invite_request = Some(request);
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while !ids.is_empty() {
        assert!(Instant::now() < deadline);
        for (id, status) in worker.poll() {
            assert!(ids.remove(&id));
            assert_eq!(status, crate::platform::notifications::Outcome::Delivered);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if cloud {
        let silence = Instant::now() + Duration::from_millis(250);
        while Instant::now() < silence {
            assert!(
                worker.take_activations().is_empty(),
                "A foreign signal activated the launcher"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let socket = address
            .strip_prefix("unix:path=")
            .unwrap()
            .split(',')
            .next()
            .unwrap();
        std::fs::write(
            std::path::Path::new(socket)
                .parent()
                .unwrap()
                .join("negative-window-passed"),
            b"ready",
        )
        .unwrap();
        use crate::platform::notifications::Activation;
        let mut observed = Vec::new();
        while observed.len() < 2 {
            observed.extend(worker.take_activations());
            assert!(
                Instant::now() < deadline,
                "Owned clicks were never observed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(observed.contains(&Activation::ShowLauncher));
        assert!(observed.contains(&Activation::OpenFriends(invite_request.unwrap())));
        assert_eq!(observed.len(), 2);
        let silence = Instant::now() + Duration::from_millis(450);
        while Instant::now() < silence {
            assert!(
                worker.take_activations().is_empty(),
                "Repeated portal signal activated the launcher twice"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
