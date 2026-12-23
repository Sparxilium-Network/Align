//! Receiving a jar into the upload staging area over the SSH `align-upload` subsystem.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::{instance::Manager, jars::{jarinfo, store::sanitize_jar_filename}, remote::audit::Audit};

/// A sender that stops sending for this long is dropped.
const IDLE: Duration = Duration::from_secs(120);

#[derive(Debug)]
pub enum Fail {
    Bad(String),
    TooLarge(String),
    Internal(String),
}

impl Fail {
    pub fn message(&self) -> &str {
        match self {
            Fail::Bad(m) | Fail::TooLarge(m) | Fail::Internal(m) => m,
        }
    }
}

pub fn too_large(max: u64) -> Fail {
    Fail::TooLarge(format!("upload exceeds {} MB", max / 1024 / 1024))
}

/// Store `body` as an upload. With `expected`, the body must be exactly that many bytes.
/// Returns the JSON reply (upload_id, size, sha256, plugin info, next step).
pub async fn receive<R: AsyncRead + Unpin>(
    mgr: &Manager,
    audit: &Audit,
    agent: &str,
    filename: &str,
    mut body: R,
    expected: Option<u64>,
) -> Result<Value, Fail> {
    let filename = sanitize_jar_filename(filename).map_err(|e| Fail::Bad(format!("{e:#}")))?;
    let up = &mgr.uploads;
    let id = up.new_id();
    let tmp = up.temp_path(&id);
    let max = mgr.cfg.max_upload_bytes;
    let res: Result<(), Fail> = async {
        let mut f = tokio::fs::File::create(&tmp).await.map_err(|e| Fail::Internal(e.to_string()))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut total: u64 = 0;
        loop {
            let n = match tokio::time::timeout(IDLE, body.read(&mut buf)).await {
                Err(_) => return Err(Fail::Bad("upload stalled: no data for 2 minutes".into())),
                Ok(Err(e)) => return Err(Fail::Bad(format!("upload interrupted: {e}"))),
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => n,
            };
            total += n as u64;
            if total > max {
                return Err(too_large(max));
            }
            f.write_all(&buf[..n]).await.map_err(|e| Fail::Internal(e.to_string()))?;
        }
        f.flush().await.map_err(|e| Fail::Internal(e.to_string()))?;
        if total == 0 {
            return Err(Fail::Bad("empty upload".into()));
        }
        if let Some(want) = expected
            && total != want
        {
            return Err(Fail::Bad(format!("upload interrupted: got {total} of {want} bytes")));
        }
        Ok(())
    }
    .await;
    let detail = json!({"filename": filename});
    if let Err(e) = res {
        let _ = tokio::fs::remove_file(&tmp).await;
        audit.record(agent, None, "upload", detail, &Err(e.message().to_string()));
        return Err(e);
    }
    let meta = match up.finalize(&id, filename, agent) {
        Ok(m) => m,
        Err(e) => {
            let msg = format!("{e:#}");
            audit.record(agent, None, "upload", detail, &Err(msg.clone()));
            return Err(Fail::Bad(msg));
        }
    };
    let plugin = jarinfo::plugin_info(&up.jar_path(&id)).ok();
    audit.record(
        agent,
        None,
        "upload",
        json!({"filename": meta.filename, "size": meta.size, "sha256": meta.sha256, "upload_id": meta.upload_id}),
        &Ok("stored".into()),
    );
    let hint = if plugin.is_some() {
        "Looks like a plugin: use plugin_deploy with this upload_id."
    } else {
        "No plugin.yml: if this is a Paper/Folia server jar use core_jar_import with this upload_id."
    };
    Ok(json!({
        "upload_id": meta.upload_id,
        "filename": meta.filename,
        "size": meta.size,
        "sha256": meta.sha256,
        "plugin": plugin,
        "expires_in_hours": 24,
        "next": hint,
    }))
}
