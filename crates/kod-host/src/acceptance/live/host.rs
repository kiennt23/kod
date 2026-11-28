//! The host under live acceptance is the real `kod-host serve`, run as a child process so a crash
//! is a real SIGKILL and a clean stop is a real SIGTERM. The child announces its startup phases on
//! stdout (`kod-host trace <phase>`); nothing else is read from it.
use anyhow::{Context, Result, ensure};
use std::{
    net::SocketAddr,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, BufReader};

/// How to start the host: the `kod-host` binary, its config, and (test builds) a loopback API.
#[derive(Clone, Debug)]
pub struct Launch {
    pub exe: PathBuf,
    pub config: PathBuf,
    pub test_api: Option<String>,
    pub ready_within: Duration,
}

pub struct Host {
    child: tokio::process::Child,
    /// Where signed operator commands go; an unspecified listen address is reached on loopback.
    pub ingress: SocketAddr,
    pub started: Instant,
}

impl Host {
    /// Starts `serve` and waits for its ingress to be announced (admission is open by then).
    pub async fn start(launch: &Launch, from_seq: i64) -> Result<Host> {
        let mut command = tokio::process::Command::new(&launch.exe);
        command
            .arg("serve")
            .arg("--config")
            .arg(&launch.config)
            .arg("--acceptance-from-seq")
            .arg(from_seq.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if let Some(api) = &launch.test_api {
            command.arg("--test-api").arg(api);
        }
        let started = Instant::now();
        let mut child = command.spawn().context("starting kod-host serve")?;
        let stdout = child.stdout.take().context("host stdout")?;
        let mut lines = BufReader::new(stdout).lines();
        let ingress = tokio::time::timeout(launch.ready_within, async {
            let mut ready = false;
            while let Some(line) = lines.next_line().await? {
                let Some(phase) = line.strip_prefix("kod-host trace ") else {
                    continue;
                };
                if phase == "ready" {
                    ready = true;
                }
                if let Some(addr) = phase.strip_prefix("ingress ") {
                    ensure!(ready, "ingress announced before ready");
                    let mut addr: SocketAddr = addr.parse().context("ingress address")?;
                    if addr.ip().is_unspecified() {
                        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
                    }
                    return Ok(addr);
                }
            }
            anyhow::bail!("host exited before it was ready")
        })
        .await;
        let ingress = match ingress {
            Ok(Ok(addr)) => addr,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                return Err(e);
            }
            Err(_) => {
                let _ = child.kill().await;
                anyhow::bail!("host not ready within {:?}", launch.ready_within);
            }
        };
        // Keep draining stdout so the child never blocks on a full pipe.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        Ok(Host {
            child,
            ingress,
            started,
        })
    }

    /// SIGTERM, then wait for the host's ordered shutdown. Err if it fails or overruns `within`
    /// (the child is then killed, and the caller must treat cleanup as unconfirmed).
    pub async fn stop(mut self, within: Duration) -> Result<()> {
        let pid = self.child.id().context("host already exited")?;
        signal(pid, libc::SIGTERM)?;
        match tokio::time::timeout(within, self.child.wait()).await {
            Ok(status) => {
                let status = status?;
                ensure!(status.success(), "host shutdown failed: {status}");
                Ok(())
            }
            Err(_) => {
                let _ = self.child.kill().await;
                anyhow::bail!("host shutdown exceeded {within:?}")
            }
        }
    }

    /// A real crash: SIGKILL, no shutdown path runs. Containers, leases and rows are left exactly
    /// as the process left them, for the next start to recover.
    pub async fn crash(mut self) -> Result<()> {
        self.child.kill().await.context("killing host")?;
        Ok(())
    }

    /// Whether the child is still running.
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

fn signal(pid: u32, sig: libc::c_int) -> Result<()> {
    let pid = libc::pid_t::try_from(pid)?;
    // SAFETY: kill(2) with a pid we spawned and still own; it only sends a signal.
    let rc = unsafe { libc::kill(pid, sig) };
    ensure!(
        rc == 0,
        "signal failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}
