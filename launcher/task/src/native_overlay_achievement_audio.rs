//! Play one embedded, CC0 cue on the local desktop's audio server.
//! No user-controlled sound path, shell, network address, or dependency on Wine.
use nix::{
    fcntl::{fcntl, FcntlArg, SealFlag},
    sys::memfd::{memfd_create, MemFdCreateFlag},
};
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::{FileTypeExt, MetadataExt}, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
};

// Source and CC0 attribution are recorded beside the embedded PCM.
const CUE: &[u8; 576_000] = include_bytes!("../../assets/audio/achievement-unlocked.pcm");
const _: &str = include_str!("../../assets/audio/achievement-unlocked.txt");

fn cue_file() -> io::Result<File> {
    let mut file = File::from(memfd_create(
        c"nexus-achievement-cue",
        MemFdCreateFlag::MFD_CLOEXEC | MemFdCreateFlag::MFD_ALLOW_SEALING,
    )?);
    file.write_all(CUE)?;
    file.rewind()?;
    fcntl(
        file.as_raw_fd(),
        FcntlArg::F_ADD_SEALS(
            SealFlag::F_SEAL_WRITE
                | SealFlag::F_SEAL_SHRINK
                | SealFlag::F_SEAL_GROW
                | SealFlag::F_SEAL_SEAL,
        ),
    )?;
    Ok(file)
}

fn trusted_player(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| {
        m.is_file() && m.uid() == 0 && m.mode() & 0o6022 == 0 && m.mode() & 0o111 != 0
    })
}

/// The notice worker owns this process. Dismissing an overlay early stops just
/// its own cue; it cannot signal the game or desktop audio service.
#[must_use]
pub(super) struct Playback(Child);
impl Drop for Playback {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn play() -> Option<Playback> {
    let uid = fs::metadata("/proc/self").ok()?.uid();
    let runtime = format!("/run/user/{uid}");
    let socket = |name| {
        fs::metadata(Path::new(&runtime).join(name))
            .is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid)
    };
    let pulse = Path::new("/usr/bin/paplay");
    let pipewire = Path::new("/usr/bin/pw-play");
    // Prefer the desktop default sink via the Pulse-compatible server, also
    // used by PipeWire desktops. Leave the generic event role unset: that role
    // can restore an unrelated mute or device. Respect the cue's own mute.
    let (binary, args) = if socket("pulse/native") && trusted_player(pulse) {
        (
            pulse,
            &[
                "--raw",
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--client-name=Nexus Achievement",
                "--stream-name=Achievement unlocked",
                "--property=application.id=org.nexus.AchievementCue",
                "--device=@DEFAULT_SINK@",
            ][..],
        )
    } else if socket("pipewire-0") && trusted_player(pipewire) {
        (
            pipewire,
            &[
                "--raw",
                "--format=s16",
                "--rate=48000",
                "--channels=2",
                r#"--properties={ application.name = "Nexus Achievement" application.id = "org.nexus.AchievementCue" node.name = "nexus.achievement-notice" media.name = "Achievement unlocked" }"#,
                "-",
            ][..],
        )
    } else {
        return None;
    };
    // Do not hand host helpers the AppImage loader path or any account data.
    let mut command = Command::new(binary);
    command
        .args(args)
        .env_clear()
        .current_dir("/")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("PIPEWIRE_RUNTIME_DIR", &runtime)
        .env("PULSE_SERVER", format!("unix:{runtime}/pulse/native"))
        .env("PULSE_BINARY", "/bin/false")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::from(cue_file().ok()?));
    let parent=std::process::id() as nix::libc::pid_t;
    // SAFETY: this executes after fork and before exec. The closure uses only
    // Linux syscalls and errno, with no locks or allocations in the child.
    unsafe {
        command.pre_exec(move|| {
            use nix::libc::{self,c_ulong};
            if libc::prctl(libc::PR_SET_PDEATHSIG,libc::SIGKILL as c_ulong,0 as c_ulong,0 as c_ulong,0 as c_ulong)<0 {
                return Err(io::Error::last_os_error());
            }
            // Cover the race where the worker's parent disappeared before prctl.
            if libc::getppid()!=parent {return Err(io::Error::from_raw_os_error(libc::EPIPE));}
            Ok(())
        });
    }
    command.spawn().ok().map(Playback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[test]
    fn achievement_cue_embeds_exact_three_seconds_in_a_rewound_sealed_fd() {
        let mut file = cue_file().unwrap();
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        assert_eq!(read.as_slice(), CUE);
        assert!(file.write_all(b"modified").is_err());
        assert_eq!(CUE.len() / (48_000 * 4), 3);
    }
}
