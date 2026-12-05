//! Observe native installer progress, acknowledge controls and settle one transfer.
#![allow(dead_code)] // The framed Core queue is the next consumer of this supervisor.

use std::io::{self, Read, Write};
use std::os::{fd::AsRawFd, unix::process::{CommandExt, ExitStatusExt}};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};

use nix::fcntl::{fcntl, FcntlArg, OFlag};
use serde_json::{json, Value};

use crate::core::invalid;
use crate::core_content_license::{Failure, Pipe};
use crate::core_install_state::Receipt;

const PREFIX: &[u8] = b"NEXUS_PROGRESS ";
const MAX_LINE: usize = 4096;

#[derive(Default)]
struct Stream {
    partial: Vec<u8>,
    last: Option<Value>,
    terminal: bool,
}

impl Stream {
    fn accept(&mut self, bytes: &[u8]) -> io::Result<bool> {
        let mut changed = false;
        for &byte in bytes {
            if byte != b'\n' {
                if self.partial.len() >= MAX_LINE { return Err(invalid("Native installer record exceeded its limit")); }
                self.partial.push(byte);
                continue;
            }
            if let Some(line) = self.partial.strip_suffix(b"\r").unwrap_or(&self.partial).strip_prefix(PREFIX) {
                let value:Value = serde_json::from_slice(line).map_err(|_|invalid("Invalid installer progress"))?;
                let seq = value["sequence"].as_u64().ok_or_else(||invalid("Invalid installer sequence"))?;
                let phase = value["phase"].as_str().filter(|phase|matches!(*phase,"initializing"|"metadata"|"downloading"|"finalizing"|"complete"|"failed"))
                    .ok_or_else(||invalid("Invalid installer phase"))?;
                if self.terminal || value["schema"] != 1 || value["event"] != "progress"
                    || self.last.as_ref().and_then(|old|old["sequence"].as_u64()).is_some_and(|old|seq<=old)
                    || !value["paused"].is_boolean() || !value["canPause"].is_boolean()
                    || !value["completedBytes"].is_u64() || !value["bytesPerSecond"].is_u64()
                    || !(value["totalBytes"].is_null() || value["totalBytes"].is_u64()) {
                    return Err(invalid("Invalid installer progress order or shape"));
                }
                self.terminal = matches!(phase,"complete"|"failed");
                self.last = Some(value);
                changed = true;
            }
            self.partial.clear();
        }
        Ok(changed)
    }

    fn project_telemetry(&self, row: &mut Value, allow_live_rate: bool) {
        let Some(progress) = &self.last else { return; };
        // Match safe integer limits in the reference. Optional metrics never
        // affect transfer control, cancellation, publication or receipt proof.
        let counter = |key: &str| progress[key].as_u64().filter(|n| *n <= (1_u64 << 53) - 1);
        let completed = progress["completedBytes"].as_u64().unwrap_or_default();
        let total = progress["totalBytes"].as_u64();
        row["downloadedBytes"] = completed.into();
        row["totalBytes"] = total.into();
        if progress["installFormat"] == "MSIXVC2" && progress["launchAvailable"] == false {
            row["installFormat"] = "MSIXVC2".into();
            row["declaredLogicalBytes"] = counter("declaredLogicalBytes").into();
        }
        row["progress"] = total.filter(|n| *n > 0 && completed <= *n)
            .map(|n| (100.0 * completed as f64 / n as f64).min(99.9)).into();
        row["networkBytes"] = counter("networkBytes").into();
        row["reusedBytes"] = counter("reusedBytes").into();
        row["bytesPerSecond"] = (allow_live_rate && self.phase() == "downloading" && !self.paused() && !self.terminal)
            .then(|| counter("bytesPerSecond").filter(|n| *n > 0)).flatten().into();
        row["transferRate"] = Value::Null;
    }

    fn phase(&self) -> &str { self.last.as_ref().and_then(|frame|frame["phase"].as_str()).unwrap_or("initializing") }
    fn paused(&self) -> bool { self.last.as_ref().is_some_and(|frame|frame["paused"]==true) }
    fn can_pause(&self) -> bool { self.phase()=="downloading" && self.last.as_ref().is_some_and(|frame|frame["canPause"]==true) }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Progress { Idle, Updated, Complete(u64), Published(u64,crate::core_import_content::Publication), UpdateReady(u64), Failed, Cancelled }
enum Completion<'a>{Native(Receipt<'a>),Imported(crate::core_import_content::Stage<'a>),Update(crate::core_game_update_plan::stage::Destination<'a>),InstalledUpdate(crate::core_install_queue::installed_update::Completion<'a>)}

pub(crate) struct Job<'a> {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    license: Pipe,
    terminal_license: Option<Failure>,
    stream: Stream,
    pending_pause: Option<bool>,
    receipt: Option<Completion<'a>>,
    cancelled: bool,
    update_ready:Option<crate::core_game_update_plan::stage::VerifiedStage<'a>>,
}

impl<'a> Job<'a> {
    pub(crate) fn spawn(command: &mut Command, receipt: Receipt<'a>) -> io::Result<Self> {
        receipt.arm_spawn_destination(command)?;
        Self::spawn_owned(command, Completion::Native(receipt))
    }
    pub(crate) fn spawn_imported(command:&mut Command,stage:crate::core_import_content::Stage<'a>)->io::Result<Self>{Self::spawn_owned(command,Completion::Imported(stage))}
    pub(crate)fn spawn_update(command:&mut Command,destination:crate::core_game_update_plan::stage::Destination<'a>)->io::Result<Self>{destination.before_spawn()?;Self::spawn_owned(command,Completion::Update(destination))}
    pub(crate) fn spawn_installed_update(command: &mut Command, completion: crate::core_install_queue::installed_update::Completion<'a>) -> io::Result<Self> {
        Self::spawn_owned(command, Completion::InstalledUpdate(completion))
    }
    pub(crate)fn take_update_ready(&mut self)->Option<crate::core_game_update_plan::stage::VerifiedStage<'a>>{self.update_ready.take()}
    fn spawn_owned(command: &mut Command, receipt: Completion<'a>) -> io::Result<Self> {
        // Finalization rejects group- or world-writable package files. Tighten
        // the inherited mask without changing the launcher or existing files.
        // SAFETY: this runs in the forked child and only calls async-signal-safe umask.
        unsafe { command.pre_exec(|| {
            let inherited = nix::libc::umask(0o777);
            nix::libc::umask(inherited | 0o022);
            Ok(())
        }) };
        let child = command.arg("--control-stdin").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let mut job = Self { child, input:None, output:None, stderr:None, license:Pipe::default(), terminal_license:None,
            stream:Stream::default(), pending_pause:None, receipt:Some(receipt), cancelled:false,update_ready:None };
        job.input = job.child.stdin.take();
        job.output = job.child.stdout.take();
        job.stderr = job.child.stderr.take();
        if let Some(stderr)=&job.stderr {
            fcntl(stderr.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        }
        let output = job.output.as_ref().ok_or_else(||invalid("Missing installer progress pipe"))?;
        fcntl(output.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        Ok(job)
    }

    fn send(&mut self,value:Value) -> io::Result<()> {
        let input = self.input.as_mut().ok_or_else(||invalid("Installer control pipe closed"))?;
        let mut data = serde_json::to_vec(&value).map_err(io::Error::other)?;
        data.push(b'\n');
        input.write_all(&data)
    }

    pub(crate) fn set_paused(&mut self,paused:bool) -> io::Result<()> {
        if self.cancelled || self.pending_pause.is_some() || !self.stream.can_pause() || self.stream.paused()==paused { return Err(invalid("Installer is not ready for that control")); }
        self.send(json!({"schema":1,"command":if paused {"pause"} else {"resume"}}))?;
        self.pending_pause = Some(paused);
        Ok(())
    }

    pub(crate) fn set_limit(&mut self,kib:u32) -> io::Result<()> {
        if kib>1_048_576 || self.stream.terminal { return Err(invalid("Invalid installer rate limit")); }
        self.send(json!({"schema":1,"command":"set-download-limit","kibPerSecond":kib}))
    }

    pub(crate) fn cancel_keep(&mut self) -> io::Result<()> {
        // The pinned CLI has no cancellation command. Only interrupt actual
        // asset streaming, after device/account preparation, and preserve the
        // stage and its fsynced receipt for a future explicit recovery.
        if !self.stream.can_pause() || self.child.try_wait()?.is_some() { return Err(invalid("Installer cannot be interrupted at this stage")); }
        self.child.kill()?;
        self.cancelled = true;
        self.input.take();
        Ok(())
    }

    pub(crate) fn update_row(&self, row: &mut Value) {
        row["status"] = if self.paused() { "paused" } else { "running" }.into();
        row["phase"] = self.phase().into();
        row["canPause"] = self.stream.can_pause().into();
        row["canCancel"] = (self.stream.can_pause() && !self.control_pending()).into();
        row["controlPending"] = self.control_pending().into();
        self.stream.project_telemetry(row, !self.control_pending() && !self.cancelled);
    }

    pub(crate) fn settle_telemetry(&self, row: &mut Value) {
        self.stream.project_telemetry(row, false);
    }

    pub(crate) fn phase(&self)->&str { self.stream.phase() }
    pub(crate) fn paused(&self)->bool { self.stream.paused() }
    pub(crate) fn control_pending(&self)->bool { self.pending_pause.is_some() }

    fn scan_stderr(&mut self) {
        let Some(stderr)=&mut self.stderr else {return;};
        let mut bytes=[0;8192];
        for _ in 0..8 {
            match stderr.read(&mut bytes) {
                Ok(0)=>{self.license.finish();self.stderr.take();break;}
                Ok(n)=>self.license.consume(&bytes[..n]),
                Err(error) if error.kind()==io::ErrorKind::WouldBlock=>break,
                Err(error) if error.kind()==io::ErrorKind::Interrupted=>continue,
                Err(_)=>{self.license=Pipe::default();self.stderr.take();break;}
            }
        }
    }

    pub(crate) fn license_failure(&self)->Option<Failure> {self.terminal_license}

    pub(crate) fn poll(&mut self) -> io::Result<Progress> {
        self.scan_stderr();
        let mut changed = false;
        if let Some(output) = self.output.as_mut() {
            let mut chunk = [0;8192];
            for _ in 0..8 {
                match output.read(&mut chunk) {
                    Ok(0) => { self.output.take(); break; }
                    Ok(n) if !self.cancelled => { changed |= self.stream.accept(&chunk[..n])?; }
                    Ok(_) => (),
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind()==io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        if self.pending_pause.is_some_and(|expected|self.stream.paused()==expected) || self.stream.terminal { self.pending_pause = None; }
        if self.output.is_none() {
            if let Some(status) = self.child.try_wait()? {
                self.input.take();
                let Some(receipt) = self.receipt.take() else { return Ok(Progress::Idle) };
                if self.cancelled { return Ok(if status.signal() == Some(nix::libc::SIGKILL) { Progress::Cancelled } else { Progress::Failed }); }
                if !status.success() {
                    // The owned child has exited. Do not wait on a descendant
                    // that might still hold stderr; take one final bounded drain.
                    self.scan_stderr();
                    self.terminal_license=self.license.trail.failure();
                    return Ok(Progress::Failed);
                }
                if self.stream.phase()!="complete" || !self.stream.partial.is_empty() { return Ok(Progress::Failed); }
                let mut last = PREFIX.to_vec();
                last.extend_from_slice(&serde_json::to_vec(self.stream.last.as_ref().unwrap()).map_err(io::Error::other)?);
                return match receipt{Completion::Update(destination)=>{let bytes=self.stream.last.as_ref().and_then(|v|v["completedBytes"].as_u64()).ok_or_else(||invalid("Missing update completed bytes"))?;let total=self.stream.last.as_ref().and_then(|v|v["totalBytes"].as_u64());self.update_ready=Some(destination.finish_terminal(bytes,total)?);Ok(Progress::UpdateReady(bytes))},Completion::Native(receipt)=>receipt.finish(&last).map(Progress::Complete),Completion::InstalledUpdate(completion)=>{let bytes=self.stream.last.as_ref().and_then(|v|v["completedBytes"].as_u64()).ok_or_else(||invalid("Missing update completed bytes"))?;completion.finish(bytes).map(Progress::Complete)},Completion::Imported(stage)=>{let bytes=self.stream.last.as_ref().and_then(|v|v["completedBytes"].as_u64()).ok_or_else(||invalid("Missing imported completed bytes"))?;stage.finish_transfer(bytes).map(|p|Progress::Published(bytes,p))}};
            }
        }
        Ok(if changed {Progress::Updated} else {Progress::Idle})
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        // If dropped during normal streaming, keep the partial transfer. In
        // setup/finalization do not signal a process possibly committing data.
        if self.stream.can_pause() && self.child.try_wait().ok().flatten().is_none() { let _=self.child.kill(); }
        self.input.take(); self.output.take(); self.stderr.take();
        let _=self.child.wait();
    }
}

#[cfg(test)]
pub(crate) fn fixture_download_telemetry(row:&mut Value,frame:&Value,live:bool){
    let mut stream=Stream::default();
    let message=format!("NEXUS_PROGRESS {frame}\n");
    assert!(stream.accept(message.as_bytes()).unwrap());
    stream.project_telemetry(row,live);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloader_tightens_only_its_inherited_umask_before_finalization() {
        use std::{fs, os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt}};

        const MASK: &str = "NEXUS_TEST_DOWNLOADER_UMASK";
        let Ok(mask) = std::env::var(MASK) else {
            // Run with real inherited masks without touching this test process's umask.
            for mask in ["0002", "0077", "0000"] {
                let output = Command::new("/bin/sh")
                    .args(["-ec", "umask \"$1\"; shift; exec \"$@\"", "sh", mask])
                    .arg(std::env::current_exe().unwrap())
                    .args(["--exact", "core_install_job::tests::downloader_tightens_only_its_inherited_umask_before_finalization"])
                    .env(MASK, mask).output().unwrap();
                assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                    "umask {mask}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            }
            return;
        };
        let inherited = u32::from_str_radix(&mask, 8).unwrap();
        let profile = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let lease = fs::File::open(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let library = crate::core_game_libraries::selected(profile.path(), &lease, owner, "default", true).unwrap();
        let stage = library.path.join("umask-fixture");
        fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
        let receipt = Receipt::begin(&lease, owner, "umask-fixture", "AAA000000001", "AAA000000001",
            "12345678-1234-abcd-9876-123456789abc", "CZ", "Fixture").unwrap();
        let mut command = Command::new("/bin/sh");
        command.current_dir(&stage).args(["-ec", r#"
            printf '%s' '<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>' > MicrosoftGame.config
            printf '%s' '<Package/>' > appxmanifest.xml
            printf '%s' 'MZ inert fixture' > Game.exe
            printf '%s\n' 'NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","paused":false,"canPause":false,"completedBytes":10,"totalBytes":10,"bytesPerSecond":0}'
        "#, "downloader"]);
        let mut job = Job::spawn(&mut command, receipt).unwrap();
        assert!(job.child.wait().unwrap().success());
        assert_eq!(job.poll().unwrap(), Progress::Complete(10));
        for file in ["MicrosoftGame.config", "appxmanifest.xml", "Game.exe"] {
            assert_eq!(fs::metadata(stage.join(file)).unwrap().mode() & 0o777, 0o666 & !(inherited | 0o022));
        }
        let outside = profile.path().join("launcher-created");
        fs::write(&outside, b"inert").unwrap();
        assert_eq!(fs::metadata(outside).unwrap().mode() & 0o777, 0o666 & !inherited);
    }

    #[test]
    fn download_telemetry_only_shows_measured_rate_and_fresh_optional_counters() {
        let mut row=json!({"progress":75,"transferRate":"legacy"});
        let mut frame=json!({"schema":1,"event":"progress","sequence":1,"phase":"downloading","paused":false,"canPause":true,"completedBytes":8,"totalBytes":16,"bytesPerSecond":4,"networkBytes":3,"reusedBytes":5});
        fixture_download_telemetry(&mut row,&frame,true);
        assert_eq!(row,json!({"progress":50.0,"transferRate":null,"totalBytes":16,"downloadedBytes":8,"bytesPerSecond":4,"networkBytes":3,"reusedBytes":5}));
        frame["paused"]=true.into();fixture_download_telemetry(&mut row,&frame,true);
        assert!(row["bytesPerSecond"].is_null());assert_eq!(row["networkBytes"],3);
        frame["paused"]=false.into();frame["totalBytes"]=Value::Null;
        frame["networkBytes"]="bad".into();frame["reusedBytes"]=(1_u64<<53).into();
        fixture_download_telemetry(&mut row,&frame,true);
        assert!(row["progress"].is_null()&&row["totalBytes"].is_null());assert!(row["networkBytes"].is_null()&&row["reusedBytes"].is_null());assert_eq!(row["bytesPerSecond"],4);
        for phase in ["metadata","finalizing","complete","failed"] {
            frame["phase"]=phase.into();fixture_download_telemetry(&mut row,&frame,true);assert!(row["bytesPerSecond"].is_null());
        }
        frame["phase"]="downloading".into();fixture_download_telemetry(&mut row,&frame,false);assert!(row["bytesPerSecond"].is_null());
    }

    #[test]
    fn progress_buffers_fragments_and_rejects_duplicate_sequence() {
        let mut stream=Stream::default();
        let frame=b"NEXUS_PROGRESS {\"schema\":1,\"event\":\"progress\",\"sequence\":1,\"phase\":\"downloading\",\"paused\":false,\"canPause\":true,\"completedBytes\":8,\"totalBytes\":16,\"bytesPerSecond\":4}\n";
        assert!(!stream.accept(&frame[..42]).unwrap());
        assert!(stream.accept(&frame[42..]).unwrap());
        assert!(stream.can_pause());
        assert!(stream.accept(frame).is_err());
    }

    #[test]
    #[ignore = "requires actual isolated signed-in SDK overlay and an empty Games root"]
    fn actual_install_acknowledges_pause_and_resume_then_commits() {
        use std::{path::PathBuf,time::{Duration, Instant}};
        let root=PathBuf::from(std::env::var_os("NEXUS_RUST_INSTALL_TEST_ROOT").unwrap());
        let offer="9MXND4PQLK3W";
        let plan=crate::core_package_plan::resolve(offer,"US").unwrap();
        let cid=plan["choices"][0]["contentId"].as_str().unwrap();
        let prepared=crate::core_install::Prepared::capture(&root,"US","US",offer,cid).unwrap();
        let (mut command, receipt)=prepared.claim_streaming("US","doom64-interactive").unwrap();
        let mut job=Job::spawn(&mut command,receipt).unwrap();
        job.set_limit(1024).unwrap();
        let start=Instant::now();
        let mut phase=0;
        loop {
            assert!(start.elapsed()<Duration::from_secs(45));
            match job.poll().unwrap() {
                Progress::Complete(bytes) => { assert_eq!(phase,3); assert!(bytes>50_000_000); break; }
                Progress::Failed | Progress::Cancelled => panic!("Native transfer did not complete"),
                _ => (),
            }
            match phase {
                0 if job.phase()=="downloading" => {
                    job.set_paused(true).unwrap(); assert!(job.control_pending()); assert!(!job.paused()); phase=1;
                }
                1 if job.paused() => {
                    assert!(!job.control_pending()); job.set_paused(false).unwrap(); assert!(job.control_pending()); phase=2;
                }
                2 if !job.paused() => {
                    assert!(!job.control_pending()); job.set_limit(0).unwrap(); phase=3;
                }
                _ => (),
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let result=crate::core::snapshot(&root).unwrap();
        assert_eq!(result["games"][0]["installState"],"ready");
        assert_eq!(result["downloads"][0]["status"],"completed");
        println!("PASS: native Xodus acknowledged real pause and resume, exited successfully, and Rust committed the DOOM 64 receipt.");
    }
}
