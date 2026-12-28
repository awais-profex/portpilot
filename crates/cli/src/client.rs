use anyhow::Result;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// CLI only needs the wire types — factor `rpc.rs` into a tiny `rpc` crate later.
/// For MVP we duplicate with a `#[path = "../../daemon/src/rpc.rs"] mod rpc;`.
#[path = "../../daemon/src/rpc.rs"]
pub mod rpc;

use rpc::*;

pub struct Client {
    path: String,
}

impl Client {
    pub fn new() -> Self {
        let data = dirs::data_dir().unwrap_or_default().join("portpilot");
        Self { path: data.join("portpilot.sock").to_string_lossy().to_string() }
    }

    pub async fn call(&self, req: Request) -> Result<Response> {
        let mut stream = UnixStream::connect(&self.path).await?;
        let frame = Frame::Request { id: 1, body: req };
        stream.write_all(format!("{}\n", serde_json::to_string(&frame)?).as_bytes()).await?;

        let (r, _) = stream.into_split();
        let mut lines = BufReader::new(r).lines();
        let line = lines.next_line().await?.ok_or_else(|| anyhow::anyhow!("eof"))?;
        match serde_json::from_str::<Frame>(&line)? {
            Frame::Response { body, .. } => Ok(body),
            _ => anyhow::bail!("unexpected frame"),
        }
    }
}
