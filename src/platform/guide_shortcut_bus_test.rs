//! Exercise the production protocol client on an owned temporary session bus.
//! This is not a physical shortcut test and never binds a key on the desktop.
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
use zbus::{
    connection::Builder,
    message::{Message, Type},
    MessageStream,
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn method(stream: &mut MessageStream, name: &str) -> Message {
    loop {
        let message = stream.next().await.unwrap().unwrap();
        if message.message_type() == Type::MethodCall {
            assert_eq!(message.header().member().unwrap().as_str(), name);
            return message;
        }
    }
}
async fn reply_request(
    server: &Connection,
    message: &Message,
    path: &OwnedObjectPath,
    fields: Options,
) {
    server.reply(&message.header(), path).await.unwrap();
    server
        .emit_signal(
            None::<&str>,
            path.as_str(),
            REQUEST,
            "Response",
            &(0u32, fields),
        )
        .await
        .unwrap();
}
async fn key_signal(server: &Connection, handle: &str, id: &str, active: bool) {
    let handle = OwnedObjectPath::try_from(handle).unwrap();
    server
        .emit_signal(
            None::<&str>,
            ROOT,
            SHORTCUTS,
            if active { "Activated" } else { "Deactivated" },
            &(handle, id, 123u64, Options::new()),
        )
        .await
        .unwrap();
}
async fn wait_press(mail: &Mutex<Mail>) {
    loop {
        if std::mem::take(&mut mail.lock().unwrap().pressed) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
#[ignore = "launches a private account-free dbus-daemon for the portal wire contract"]
fn overlay_hotkey_private_bus_binds_and_delivers_only_the_owned_activation() {
    let temp = tempfile::tempdir().unwrap();
    let address_arg = format!("--address=unix:path={}/bus", temp.path().display());
    let mut daemon = Daemon(
        Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1", &address_arg])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        timeout(Duration::from_secs(8), async {
            let server = Builder::address(address.trim())
                .unwrap()
                .build()
                .await
                .unwrap();
            server.request_name(DESKTOP).await.unwrap();
            let mut stream = MessageStream::from(&server);
            let client = Builder::address(address.trim())
                .unwrap()
                .build()
                .await
                .unwrap();
            let handle = request_path(&client, "session", "nexus_overlay").unwrap();
            let create_path = request_path(&client, "request", "create_overlay").unwrap();
            let bind_path = request_path(&client, "request", "bind_overlay").unwrap();
            let mail = Mutex::new(Mail::default());
            let configure = tokio::sync::Notify::new();
            let drive = async {
                let register = method(&mut stream, "Register").await;
                let (app, options): (String, Fields) = register.body().deserialize().unwrap();
                assert_eq!(app, APP_ID);
                assert!(options.is_empty());
                server.reply(&register.header(), &()).await.unwrap();
                let create = method(&mut stream, "CreateSession").await;
                let options: Fields = create.body().deserialize().unwrap();
                assert_eq!(
                    <&str>::try_from(&options["handle_token"]).unwrap(),
                    "create_overlay"
                );
                reply_request(
                    &server,
                    &create,
                    &create_path,
                    Options::from([("session_handle", Value::from(handle.as_str().to_owned()))]),
                )
                .await;
                let bind = method(&mut stream, "BindShortcuts").await;
                let (session, entries, parent, options): (
                    OwnedObjectPath,
                    Shortcuts,
                    String,
                    Fields,
                ) = bind.body().deserialize().unwrap();
                assert_eq!(session, handle);
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].0, ID);
                assert_eq!(
                    <&str>::try_from(&entries[0].1["preferred_trigger"]).unwrap(),
                    "ALT+h"
                );
                assert!(parent.is_empty());
                assert_eq!(
                    <&str>::try_from(&options["handle_token"]).unwrap(),
                    "bind_overlay"
                );
                let rows = vec![(
                    ID,
                    Options::from([("trigger_description", Value::from("Meta+G"))]),
                )];
                reply_request(
                    &server,
                    &bind,
                    &bind_path,
                    Options::from([("shortcuts", Value::from(rows))]),
                )
                .await;
                loop {
                    if mail.lock().unwrap().update == Some(Status::Active("Meta+G".into())) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                key_signal(&server, "/foreign/session", ID, true).await;
                key_signal(&server, handle.as_str(), "foreign-action", true).await;
                tokio::time::sleep(Duration::from_millis(30)).await;
                assert!(!mail.lock().unwrap().pressed);
                key_signal(&server, handle.as_str(), ID, true).await;
                wait_press(&mail).await;
                key_signal(&server, handle.as_str(), ID, true).await;
                tokio::time::sleep(Duration::from_millis(30)).await;
                assert!(
                    !mail.lock().unwrap().pressed,
                    "Held key must not toggle repeatedly"
                );
                key_signal(&server, handle.as_str(), ID, false).await;
                key_signal(&server, handle.as_str(), ID, true).await;
                wait_press(&mail).await;
                configure.notify_one();
                let edit = method(&mut stream, "ConfigureShortcuts").await;
                let (editing, parent, _): (OwnedObjectPath, String, Fields) =
                    edit.body().deserialize().unwrap();
                assert_eq!(editing, handle);
                assert!(parent.is_empty());
                server.reply(&edit.header(), &()).await.unwrap();
                server
                    .emit_signal(
                        None::<&str>,
                        handle.as_str(),
                        SESSION,
                        "Closed",
                        &Options::new(),
                    )
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(
                watch(
                    &client,
                    &handle,
                    "Fixture overlay",
                    "ALT+h",
                    &mail,
                    &configure
                ),
                drive
            );
            assert_eq!(
                result.unwrap_err().to_string(),
                "Desktop closed the shortcut session"
            );
        })
        .await
        .unwrap();
    });
}
