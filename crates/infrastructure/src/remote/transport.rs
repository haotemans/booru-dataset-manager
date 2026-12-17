//! No host, command, SSH option, local path or credential comes from a frame.
//! The administrator must have configured an SSH subsystem and a trusted host.
use super::{Result, BAD, INVALID, RESPONSE};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(120);
const FAILED: &str = "SSH read failed or timed out; verify the local host alias, pinned host key, read-only subsystem and catalog stamp";

pub(super) fn read_frame(reader: impl Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader
        .take(RESPONSE as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| INVALID)?;
    if data.len() > RESPONSE {
        return Err(INVALID);
    }
    Ok(data)
}

fn ssh(alias: &str) -> Result<Command> {
    if !(5..=64).contains(&alias.len())
        || !alias.starts_with("bdm-")
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(BAD);
    }
    // Never resolve a same-named binary in the caller's working directory.
    #[cfg(windows)]
    let program = PathBuf::from(std::env::var_os("SystemRoot").ok_or(FAILED)?)
        .join("System32")
        .join("OpenSSH")
        .join("ssh.exe");
    #[cfg(not(windows))]
    let program = PathBuf::from("/usr/bin/ssh");
    if !program.is_absolute() {
        return Err(FAILED);
    }
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        // A background thumbnail request must not open or focus a console.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.args([
        "-T",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oUpdateHostKeys=no",
        "-oConnectionAttempts=1",
        "-oConnectTimeout=10",
        "-oClearAllForwardings=yes",
        "-oForwardAgent=no",
        "-oForwardX11=no",
        "-oPermitLocalCommand=no",
        "-oControlMaster=no",
        "-oControlPath=none",
        "-s",
        alias,
        "bdm-read-v1",
    ]);
    Ok(command)
}

pub(super) fn exchange(alias: &str, request: Vec<u8>) -> Result<Vec<u8>> {
    let mut child = ssh(alias)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)?;
    let deadline = Instant::now() + TIMEOUT;
    let result = (|| {
        let mut input = child.stdin.take().ok_or(FAILED)?;
        let output = child.stdout.take().ok_or(FAILED)?;
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .spawn(move || {
                let sent = input.write_all(&request);
                drop(input); // EOF terminates the single bounded request.
                let _ = tx.send(sent.map_err(|_| FAILED).and_then(|_| read_frame(output)));
            })
            .map_err(|_| FAILED)?;
        let response = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| FAILED)??;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().map_err(|_| FAILED)? {
                return status.success().then_some(response).ok_or(FAILED);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(FAILED)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_fixed_named_subsystem_with_non_interactive_host_verification() {
        for alias in [
            "",
            "-F",
            "bdm-",
            "bdm-a b",
            "bdm-user@host",
            "bdm-a\n",
            "anything",
        ] {
            assert!(ssh(alias).is_err());
        }
        let command = ssh("bdm-lab").unwrap();
        let args: Vec<_> = command.get_args().map(|v| v.to_str().unwrap()).collect();
        assert!(args.ends_with(&["-s", "bdm-lab", "bdm-read-v1"]));
        assert!(args.contains(&"-oStrictHostKeyChecking=yes"));
        assert!(args.contains(&"-oBatchMode=yes"));
        assert!(args.contains(&"-oClearAllForwardings=yes"));
    }
}
