mod config;
mod fsguard;
mod instance;
mod jars;
mod remote;
mod slp;
mod text;
mod util;

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::{instance::Manager, remote::{audit::Audit, ssh}, text::redact::Redactor};

#[derive(Parser)]
#[command(name = "align-agent", version = util::VERSION, about = "Runs Minecraft servers as their parent process; managed by the Align GUI over SSH")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the agent (SSH on ALIGN_SSH_LISTEN).
    Serve,
    /// Register a server folder already moved into <data>/instances/<name>/ (run by the
    /// host-side `align-import`, which does the move).
    Adopt {
        name: String,
        /// Core jar inside the folder; found automatically when there is exactly one.
        #[arg(long)]
        jar: Option<String>,
        /// Heap size, e.g. 4G.
        #[arg(long, default_value = "2G")]
        memory: String,
        /// Java feature version (8, 11, 17, 21, 25); default: what the jar's version needs.
        #[arg(long)]
        java: Option<String>,
    },
    /// Read a jar from standard input and print which server it is; exit code 3 when it is none.
    /// `align-import` asks this before it moves a folder the container cannot see.
    ServerJar,
    /// Print the SSH host key fingerprint the GUI should see.
    Fingerprint,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,rmcp=warn,russh=warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    // reqwest (PaperMC, Adoptium) needs a process-wide rustls provider.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    if let Cmd::ServerJar = cli.cmd {
        return server_jar();
    }
    let cfg = config::Config::from_env()?;
    let paths = cfg.paths();
    match cli.cmd {
        Cmd::Serve => serve(cfg).await,
        Cmd::Adopt { name, jar, memory, java } => {
            let mgr = Manager::new(cfg, Redactor::default())?;
            let m = mgr.adopt(&name, jar.as_deref(), &memory, java.as_deref()).await?;
            println!(
                "registered '{}' ({:?}, jar {}, java {}, memory {}); the agent lists it on the next refresh",
                m.name,
                m.kind,
                m.core_label(),
                m.java,
                m.memory
            );
            Ok(())
        }
        Cmd::ServerJar => server_jar(),
        Cmd::Fingerprint => {
            paths.ensure()?;
            let key = ssh::load_or_create_host_key(&paths.ssh_dir().join("host_ed25519"))?;
            println!("{}", ssh::fingerprint(key.public_key()));
            Ok(())
        }
    }
}

/// Larger files are no server jar.
const SERVER_JAR_MAX: u64 = 256 * 1024 * 1024;

fn server_jar() -> Result<()> {
    use std::io::Read;
    let mut jar = Vec::new();
    std::io::stdin().take(SERVER_JAR_MAX).read_to_end(&mut jar)?;
    match jars::jarinfo::read_server_jar(std::io::Cursor::new(jar)) {
        Some(j) => println!("{} {}", j.loader, j.game_version),
        None => std::process::exit(3),
    }
    Ok(())
}

async fn serve(cfg: config::Config) -> Result<()> {
    let paths = cfg.paths();
    paths.ensure()?;
    if !cfg.eula_accepted {
        tracing::warn!("the Minecraft EULA has not been accepted in setup: instance_create is refused until it is");
    }
    let redactor = Redactor::default();
    let audit = Arc::new(Audit::new(paths.audit_file(), redactor.clone()));
    let mgr = Manager::new(cfg.clone(), redactor)?;
    mgr.uploads.cleanup();
    mgr.downloads.cleanup();

    let listening = ssh::SshService {
        listen: cfg.ssh_listen,
        keys_file: cfg.admin_keys.clone(),
        host_key_file: paths.ssh_dir().join("host_ed25519"),
        mgr: mgr.clone(),
        audit,
    }
    .spawn()
    .await?;
    if listening.is_none() {
        tracing::warn!("no admin key: servers still run (autostart), but the GUI cannot connect");
    }

    let m3 = mgr.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            m3.uploads.cleanup();
            m3.downloads.cleanup();
        }
    });
    tokio::spawn(mgr.clone().autostart_all());

    shutdown_signal().await;
    tracing::info!("shutdown requested: stopping servers first");
    mgr.shutdown_all().await;
    tracing::info!("bye");
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
        tokio::select! {
            _ = term.recv() => {},
            _ = int.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
