use super::*;
use std::os::unix::fs::DirBuilderExt;
use std::process::Command;

const ID: &str = "update-1234567890abcdef1234567890abcdef";
const BASE: &str = "9NJDD0JGPP2Q";
const CID: &str = "74191251-9159-496a-a091-474de4b86c27";
const MARKER: &str = ".nexus-update-incomplete-v1";
const INSTALL_ACCOUNT: &str = "original-installer@example.invalid";

fn manifest(version: &str) -> String {
    format!(
        r#"<Game><Identity Name="Fixture.Package" Version="{version}"/><StoreId>{BASE}</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#
    )
}

struct Fixture {
    _root: tempfile::TempDir,
    profile: PathBuf,
    path: PathBuf,
    prefix: PathBuf,
    game: Value,
    binding: Value,
    dir: File,
    uid: u32,
}
impl Fixture {
    fn new(imported: bool) -> Self { Self::with_receipt(imported,true) }

    fn with_receipt(imported:bool, pending:bool)->Self {
        let root = tempfile::Builder::new()
            .prefix("installed-update-test-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = root.path().join("service");
        let prefix = root.path().join("prefix");
        let path = if imported {
            root.path().join("game")
        } else {
            profile.join("Games/native-fixture")
        };
        for p in [&profile, &prefix, &path] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(p)
                .unwrap();
        }
        fs::write(prefix.join("profile.sav"), b"prefix save").unwrap();
        fs::write(path.join("Game.exe"), b"MZ inert old game").unwrap();
        fs::write(path.join("MicrosoftGame.config"), manifest("1.0.0.0")).unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        fs::write(
            path.join(".xodus-streaming.msixvc"),
            b"old fixture container",
        )
        .unwrap();
        fs::write(path.join("DLC.data"), b"DLC stays").unwrap();
        fs::write(path.join("local.sav"), b"file save").unwrap();
        let uid = owner().unwrap();
        let dir = profile_directory(&profile, uid).unwrap();
        let folder = fs::metadata(&path).unwrap();
        if imported {
            let mut game = crate::core_import::inspect(&path).unwrap();
            game["title"] = "Custom title".into();
            game["licenseAccount"] = INSTALL_ACCOUNT.into();
            game["runtime"] = "preserved-runtime".into();
            game["runtimePrefixes"] = json!({"fixture":prefix});
            crate::core_import::save(&dir, &json!({"games":[game]})).unwrap();
        } else {
            let receipt = json!({"schema":1,"offer":BASE,"base":BASE,"title":"Native fixture","device":folder.dev(),"inode":folder.ino(),"state":"complete","bytes":100,"licenseAccount":INSTALL_ACCOUNT});
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(profile.join("rust-install-native-fixture.json"))
                .unwrap();
            file.write_all(&serde_json::to_vec(&receipt).unwrap())
                .unwrap();
        }
        let game = crate::core::snapshot(&profile).unwrap()["games"][0].clone();
        let binding = json!({"schema":1,"id":ID,"gameId":game["id"],"baseProductId":BASE,"productId":BASE,"title":game["title"],"destination":path,"device":folder.dev().to_string(),"inode":folder.ino().to_string(),"packageName":"Fixture.Package","status":"pending","market":"US","contentId":CID,"accountKey":"a".repeat(64)});
        if pending {save(&dir, ID, &binding, true).unwrap();}
        Self {
            _root: root,
            profile,
            path,
            prefix,
            game,
            binding,
            dir,
            uid,
        }
    }
    fn completion(&self, binding: Value) -> Completion<'_> {
        Completion {
            profile: &self.profile,
            dir: &self.dir,
            uid: self.uid,
            id: ID,
            binding,
        }
    }
    fn find(&self) -> Value {
        crate::core::snapshot(&self.profile).unwrap()["downloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == ID)
            .unwrap()
            .clone()
    }
    fn command(&self, script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .env_clear()
            .env("FIXTURE_MANIFEST", manifest("2.0.0.0"))
            .current_dir(&self.path)
            .args(["-c", script]);
        command
    }
}

#[test]
fn owned_sdk_child_interruption_then_resume_refreshes_both_game_types() {
    for imported in [true, false] {
        let f = Fixture::new(imported);
        let original_receipt = (!imported)
            .then(|| fs::read(f.profile.join("rust-install-native-fixture.json")).unwrap());
        let mut paused = f.command(r#"
            printf '%s' '{}' > .nexus-update-incomplete-v1
            printf '%s\n' 'NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"downloading","paused":false,"canPause":true,"completedBytes":4,"totalBytes":24,"bytesPerSecond":10}'
            IFS= read -r block
        "#);
        let mut job =
            Job::spawn_installed_update(&mut paused, f.completion(f.binding.clone())).unwrap();
        let start = std::time::Instant::now();
        while job.phase() != "downloading" {
            assert!(start.elapsed() < Duration::from_secs(5));
            job.poll().unwrap();
            std::thread::yield_now();
        }
        job.cancel_keep().unwrap();
        loop {
            assert!(start.elapsed() < Duration::from_secs(5));
            match job.poll().unwrap() {
                Progress::Cancelled => break,
                Progress::Idle | Progress::Updated => std::thread::yield_now(),
                other => panic!("{other:?}"),
            }
        }
        drop(job);
        assert_eq!(f.find()["canResumeRecovered"], true);
        assert!(crate::core_play::game_path(&f.profile, &f.game).is_err());
        let (reopened, _) =
            receipt(&profile_directory(&f.profile, f.uid).unwrap(), f.uid, ID).unwrap();
        checked_game(&f.profile, &f.dir, f.uid, &reopened).unwrap();
        let mut resumed = f.command(r#"
            test -f .nexus-update-incomplete-v1 || exit 2
            printf '%s' "$FIXTURE_MANIFEST" > MicrosoftGame.config
            printf '%s' 'MZ inert new game' > Game.exe
            rm .nexus-update-incomplete-v1
            printf '%s\n' 'NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","paused":false,"canPause":false,"completedBytes":24,"totalBytes":24,"bytesPerSecond":0}'
        "#);
        let row = Mutex::new(public_row(&reopened, "queued"));
        let (_tx, rx) = mpsc::sync_channel(4);
        drive(
            Job::spawn_installed_update(&mut resumed, f.completion(reopened)).unwrap(),
            &row,
            &rx,
        )
        .unwrap();
        assert_eq!(f.find()["status"], "completed");
        assert_eq!(f.find()["canResumeRecovered"], false);
        let game = crate::core::snapshot(&f.profile).unwrap()["games"][0].clone();
        assert_eq!(game["id"], f.game["id"]);
        assert_eq!(game["title"], f.game["title"]);
        assert_eq!(game["licenseAccount"], INSTALL_ACCOUNT);
        assert_eq!(
            fs::metadata(&f.path).unwrap().ino().to_string(),
            f.binding["inode"].as_str().unwrap()
        );
        assert_eq!(
            crate::core_import::inspect(&f.path).unwrap()["installedVersion"],
            "2.0.0.0"
        );
        assert!(crate::core_play::game_path(&f.profile, &game).is_ok());
        assert_eq!(fs::read(f.path.join("DLC.data")).unwrap(), b"DLC stays");
        assert_eq!(fs::read(f.path.join("local.sav")).unwrap(), b"file save");
        assert_eq!(
            fs::read(f.prefix.join("profile.sav")).unwrap(),
            b"prefix save"
        );
        if imported {
            assert_eq!(game["installedVersion"], "2.0.0.0");
            assert_eq!(game["runtimePrefixes"], f.game["runtimePrefixes"]);
        } else {
            assert_eq!(
                fs::read(f.profile.join("rust-install-native-fixture.json")).unwrap(),
                original_receipt.unwrap()
            );
        }
    }
}

#[test]
fn never_mark_complete_if_backend_leaves_barrier_or_destination_differs() {
    let f = Fixture::new(true);
    fs::write(f.path.join(MARKER), b"pending").unwrap();
    assert!(f.completion(f.binding.clone()).finish(10).is_err());
    let mut wrong = f.binding.clone();
    wrong["inode"] = "0".into();
    assert!(checked_game(&f.profile, &f.dir, f.uid, &wrong).is_err());
    assert_eq!(f.find()["status"], "paused");
    assert!(
        capture_target(&f.profile, f.game["id"].as_str().unwrap(), "update-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", None)
            .err()
            .unwrap()
            .to_string()
            .contains("Resume")
    );
    assert!(ensure_destination(
        &f.profile,
        &json!({"games":[{"id":"other","path":f.path.join("nested") }]}),
        &f.game,
        &f.path
    )
    .is_err());
}

#[test]
fn waiting_update_restores_cancels_and_refuses_a_replaced_installation() {
    let f=Fixture::with_receipt(true,false);
    let game=f.game["id"].as_str().unwrap();
    let mut queue=waiting::Waiting::restore(&f.profile);
    queue.attach(&f.profile).unwrap();
    let row=queue.enqueue_update(&f.profile,game,"US","original",None,&[]).unwrap();
    let id=row["id"].as_str().unwrap();
    assert_eq!(row["kind"],"update");assert_eq!(row["destination"],json!(f.path));assert!(valid_task(id));
    assert!(!f.profile.join(name(id).unwrap()).exists());
    assert_eq!(queue.enqueue_update(&f.profile,game,"US","original",None,&[]).unwrap_err().kind(),io::ErrorKind::AlreadyExists);
    drop(queue);
    let mut queue=waiting::Waiting::restore(&f.profile);
    let mut rows=Vec::new();queue.project(&mut rows);
    assert_eq!(rows[0]["status"],"paused");assert_eq!(rows[0]["gameId"],game);
    let correct=json!({"stored":true,"username":"original"});
    assert!(queue.pump(&f.profile,"US",&correct).0.is_none());
    assert!(queue.resume(id,"US",&json!({"stored":true,"username":"another"})).is_err());
    assert!(queue.cancel(id).unwrap());assert_eq!(fs::read(f.path.join("local.sav")).unwrap(),b"file save");
    drop(queue);
    let mut queue=waiting::Waiting::restore(&f.profile);
    rows.clear();queue.project(&mut rows);
    assert_eq!(rows.len(),1);assert_eq!(rows[0]["id"],id);assert_eq!(rows[0]["status"],"cancelled");
    let row=queue.enqueue_update(&f.profile,game,"US","original",None,&[]).unwrap();
    let id=row["id"].as_str().unwrap();
    // Keep the previously bound, inert installation at a known sibling path.
    let retained=f.path.with_file_name("retained-fixture");
    fs::rename(&f.path,&retained).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&f.path).unwrap();
    fs::write(f.path.join("local.sav"),b"replacement save").unwrap();
    let (worker,changed)=queue.pump(&f.profile,"US",&correct);
    assert!(worker.is_none() && changed);assert!(!f.profile.join(name(id).unwrap()).exists());
    assert_eq!(fs::read(retained.join("local.sav")).unwrap(),b"file save");
    assert_eq!(fs::read(f.path.join("local.sav")).unwrap(),b"replacement save");
    rows.clear();queue.project(&mut rows);assert_eq!(rows.iter().find(|r|r["id"]==id).unwrap()["status"],"failed");
    eprintln!("[waiting-update] paused-after-reopen=true cancel-keeps-save=true wrong-owner-refused=true replacement-inode-refused-before-worker=true");
}

#[test]
fn update_during_play_refuses_overlapping_alias_and_wrong_account_before_worker() {
    use std::os::unix::fs::symlink;

    let f = Fixture::with_receipt(true, false);
    let mut queued = f.binding.clone();
    for key in ["market", "contentId", "accountKey"] {
        queued.as_object_mut().unwrap().remove(key);
    }
    assert!(valid_queued_target(&queued, ID));
    f.dir.try_lock().unwrap();
    let alias = f.path.with_file_name("play-alias");
    symlink(&f.path, &alias).unwrap();
    let transfer = |path| PlayTransfer {
        lease: f.dir.try_clone().unwrap(),
        account: INSTALL_ACCOUNT.into(),
        protected: crate::core_install::PlayPaths::capture(vec![path]).unwrap(),
    };

    let overlap = Queue::start_queued_update_during_play(
        &f.profile,
        "US",
        &queued,
        INSTALL_ACCOUNT,
        transfer(alias),
    )
    .err()
    .unwrap();
    assert!(overlap.to_string().contains("overlaps the running game"));
    let wrong_account = Queue::start_queued_update_during_play(
        &f.profile,
        "US",
        &queued,
        "another@example.invalid",
        transfer(f.prefix.clone()),
    )
    .err()
    .unwrap();
    assert!(wrong_account.to_string().contains("Store account"));
    assert!(matches!(
        profile_directory(&f.profile, f.uid).unwrap().try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    assert!(!f.profile.join(name(ID).unwrap()).exists());
    assert!(!f.path.join(MARKER).exists());
    assert_eq!(fs::read(f.path.join("local.sav")).unwrap(), b"file save");
}

#[test]
fn update_during_play_keeps_the_pinned_sdk_working_directory() {
    let f = Fixture::with_receipt(true, false);
    let helper = f.path.with_file_name("fixture-sdk");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&helper)
        .unwrap()
        .write_all(b"#!/bin/sh\n[ \"$7\" = '.' ] || exit 1\nprintf inert > \"$7/witness\"\n")
        .unwrap();
    let command = |destination: &Path| {
        let mut command = Command::new(&helper);
        command
            .current_dir(&f.path)
            .args(["--credential-store", "portable", "--profile"])
            .arg(&f.profile)
            .args(["streaming", BASE])
            .arg(destination);
        command
    };
    assert!(arm_play_update_destination(&mut command(&f.path), &f.path, &f.binding).is_err());
    let mut pinned = command(Path::new("."));
    arm_play_update_destination(&mut pinned, &f.path, &f.binding).unwrap();

    let retained = f.path.with_file_name("original-game");
    fs::rename(&f.path, &retained).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&f.path).unwrap();
    assert!(arm_play_update_destination(&mut command(Path::new(".")), &f.path, &f.binding).is_err());
    assert!(pinned.status().unwrap().success());
    assert_eq!(fs::read(retained.join("witness")).unwrap(), b"inert");
    assert!(!f.path.join("witness").exists());
}

#[test]
fn update_during_play_rejects_aliased_scratch_files_and_interrupted_sdk_updates() {
    use std::os::unix::fs::symlink;
    let f=Fixture::with_receipt(true,false);
    let target=crate::core::directory(&f.path).unwrap();
    assert!(check_play_update_outputs(&f.path,&target,f.uid).is_ok());
    let scratch=f.path.join(".xodus-streaming-tmp.msixvc");
    let unrelated=f.path.with_file_name("other-game-save");
    fs::write(&unrelated,b"original save").unwrap();
    for hard in [false,true] {
        if hard {fs::hard_link(&unrelated,&scratch)} else {symlink(&unrelated,&scratch)}.unwrap();
        assert!(check_play_update_outputs(&f.path,&target,f.uid).is_err());
        assert_eq!(fs::read(&unrelated).unwrap(),b"original save");
        fs::remove_file(&scratch).unwrap();
    }
    fs::write(f.path.join(MARKER),b"{}").unwrap();
    assert!(requires_recovery(&f.path).unwrap());
    assert!(check_play_update_outputs(&f.path,&target,f.uid).is_err());
}
