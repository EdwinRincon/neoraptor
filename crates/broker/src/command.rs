//! What a local command prints, with a limit on its time and its output.

use crate::report::brief;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::time::timeout;

pub(crate) const NFT: &str = "/usr/sbin/nft";

const COMMAND_LIMIT: Duration = Duration::from_secs(5);
/// For a file, and for each output of a command.
pub(crate) const LONGEST_TEXT: u64 = 64 * 1024;

/// What was read, or why it could not be.
pub(crate) type Reading = Result<String, String>;

/// What a successful command prints. The command never outlives this call, so a late one
/// cannot change the host.
pub(crate) async fn output_of(program: &str, args: &[&str]) -> Reading {
    let mut child = spawn(program, args)?;
    let output = output(&mut child, program, COMMAND_LIMIT).await;
    if output.is_err() {
        // Does nothing if the command ended. Bounded, because the kernel can delay the end.
        let _ = timeout(COMMAND_LIMIT, child.kill()).await;
    }
    output
}

/// The same with a shorter limit, and without waiting until a hung command is gone. It is
/// killed, but it may still take effect after this call.
pub(crate) async fn output_within(program: &str, args: &[&str], limit: Duration) -> Reading {
    output(&mut spawn(program, args)?, program, limit).await
}

fn spawn(program: &str, args: &[&str]) -> Result<Child, String> {
    Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| brief(&format!("{program}: {error}")))
}

async fn output(child: &mut Child, program: &str, limit: Duration) -> Reading {
    timeout(limit, finish(child))
        .await
        .unwrap_or_else(|_| Err("did not end in time".to_owned()))
        .map_err(|problem| brief(&format!("{program}: {problem}")))
}

async fn finish(child: &mut Child) -> Reading {
    let output = bounded(child.stdout.take()).await?;
    let errors = bounded(child.stderr.take()).await?;
    let status = child.wait().await.map_err(|error| error.to_string())?;
    if status.success() {
        Ok(output)
    } else {
        Err(format!("{status}: {errors}"))
    }
}

async fn bounded(stream: Option<impl AsyncRead + Unpin>) -> Reading {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        stream
            .take(LONGEST_TEXT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| error.to_string())?;
    }
    complete_text(bytes)
}

pub(crate) fn complete_text(bytes: Vec<u8>) -> Reading {
    if bytes.len() as u64 > LONGEST_TEXT {
        return Err("the text is too long".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "not valid text".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn a_command_that_does_not_end_is_stopped() {
        let started = Instant::now();
        let reading = output_of("/usr/bin/sleep", &["60"]).await;
        assert!(reading.is_err_and(|detail| detail.contains("in time")));
        assert!(started.elapsed() < COMMAND_LIMIT * 2);
    }

    #[tokio::test]
    async fn a_command_with_too_much_output_is_refused() {
        let reading = output_of("/usr/bin/yes", &[]).await;
        assert!(reading.is_err_and(|detail| detail.contains("too long")));
    }

    #[tokio::test]
    async fn a_failed_command_gives_its_own_message() {
        let reading = output_of("/usr/bin/cat", &["/neoraptor-does-not-exist"]).await;
        assert!(reading.is_err_and(|detail| detail.contains("neoraptor-does-not-exist")));
    }
}
