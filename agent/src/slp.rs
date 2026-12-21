//! Server List Ping: the player count a client sees in its server list. Needs no RCON and no
//! password, works for Paper, Folia and Velocity, and is not written to the server log.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const TIMEOUT: Duration = Duration::from_secs(2);
/// A status reply is JSON with a favicon at most; anything larger is not a Minecraft server.
const MAX_REPLY: usize = 256 * 1024;

fn put_varint(out: &mut Vec<u8>, v: i32) {
    let mut v = v as u32;
    loop {
        if v & !0x7f == 0 {
            out.push(v as u8);
            return;
        }
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

async fn get_varint(s: &mut TcpStream) -> Result<i32> {
    let mut v: u32 = 0;
    for i in 0..5 {
        let b = s.read_u8().await?;
        v |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(v as i32);
        }
    }
    bail!("varint too long")
}

fn packet(id: i32, body: &[u8]) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint(&mut inner, id);
    inner.extend_from_slice(body);
    let mut out = Vec::new();
    put_varint(&mut out, inner.len() as i32);
    out.extend(inner);
    out
}

/// The status JSON of the server at host:port.
pub async fn status(host: &str, port: u16) -> Result<serde_json::Value> {
    tokio::time::timeout(TIMEOUT, async {
        let mut s = TcpStream::connect((host, port)).await.context("connect")?;
        let mut hs = Vec::new();
        put_varint(&mut hs, -1); // protocol version: "any" for a status request
        put_varint(&mut hs, host.len() as i32);
        hs.extend_from_slice(host.as_bytes());
        hs.extend_from_slice(&port.to_be_bytes());
        put_varint(&mut hs, 1); // next state: status
        let mut req = packet(0, &hs);
        req.extend(packet(0, &[]));
        s.write_all(&req).await?;
        let len = get_varint(&mut s).await? as usize;
        if len == 0 || len > MAX_REPLY {
            bail!("unexpected reply length {len}");
        }
        let mut buf = vec![0u8; len];
        s.read_exact(&mut buf).await?;
        let mut cur = &buf[..];
        let mut read = || -> Result<i32> {
            let mut v: u32 = 0;
            for i in 0..5 {
                let (&b, rest) = cur.split_first().context("short reply")?;
                cur = rest;
                v |= u32::from(b & 0x7f) << (7 * i);
                if b & 0x80 == 0 {
                    return Ok(v as i32);
                }
            }
            bail!("varint too long")
        };
        if read()? != 0 {
            bail!("not a status reply");
        }
        let n = read()? as usize;
        let json = cur.get(..n).context("short reply")?;
        Ok(serde_json::from_slice(json)?)
    })
    .await
    .context("timed out")?
}

/// Online players, or None when the server does not answer.
pub async fn online_players(host: &str, port: u16) -> Option<u32> {
    let v = status(host, port).await.ok()?;
    v.get("players")?.get("online")?.as_u64().map(|n| n as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints() {
        let enc = |v| {
            let mut o = Vec::new();
            put_varint(&mut o, v);
            o
        };
        assert_eq!(enc(0), [0]);
        assert_eq!(enc(300), [0xac, 0x02]);
        assert_eq!(enc(-1), [0xff, 0xff, 0xff, 0xff, 0x0f]);
    }

    #[tokio::test]
    async fn reads_the_player_count() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut b = [0u8; 64];
            let _ = s.read(&mut b).await;
            let json = br#"{"version":{"name":"x","protocol":1},"players":{"max":20,"online":3}}"#;
            let mut body = Vec::new();
            put_varint(&mut body, json.len() as i32);
            body.extend_from_slice(json);
            s.write_all(&packet(0, &body)).await.unwrap();
        });
        assert_eq!(online_players("127.0.0.1", port).await, Some(3));
    }
}
