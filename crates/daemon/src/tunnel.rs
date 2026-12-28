use crate::watcher::SharedState;
use portpilot_core::model::Event;
use portpilot_core::tunnel::{extract_url,is_provider_available,TunnelInfo,TunnelProvider};
use std::{process::Stdio,sync::Arc,time::Duration};
use tokio::{io::{AsyncBufReadExt,BufReader},process::Command,sync::mpsc};
pub async fn start_tunnel(state:Arc<SharedState>,port:u16,provider:TunnelProvider)->anyhow::Result<TunnelInfo>{
 let _guard=state.tunnel_start_lock.lock().await;
 if !state.ports.read().await.iter().any(|p|p.port==port){anyhow::bail!("port {port} is not currently bound — nothing to tunnel")}
 if state.tunnels.read().await.contains_key(&port){anyhow::bail!("tunnel already running on port {port}")}
 if !is_provider_available(&provider){anyhow::bail!("{} not found in PATH",provider.binary())}
 let local=format!("http://127.0.0.1:{port}");let mut cmd=Command::new(provider.binary());
 match provider{TunnelProvider::Cloudflared=>{cmd.args(["tunnel","--url",&local,"--no-autoupdate"]);},TunnelProvider::Ngrok=>{cmd.args(["http",&port.to_string()]);}}
 cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
 #[cfg(unix)]{use std::os::unix::process::CommandExt;unsafe{cmd.as_std_mut().pre_exec(||{if libc::setpgid(0,0)==-1{return Err(std::io::Error::last_os_error())}#[cfg(target_os="linux")]if libc::prctl(libc::PR_SET_PDEATHSIG,libc::SIGTERM as libc::c_ulong)==-1{return Err(std::io::Error::last_os_error())}Ok(())});}}
 let mut child=cmd.spawn()?;let pid=child.id().ok_or_else(||anyhow::anyhow!("tunnel process has no pid"))?;
 let(tx,mut rx)=mpsc::channel::<String>(128);
 if let Some(out)=child.stdout.take(){let tx=tx.clone();tokio::spawn(async move{let mut lines=BufReader::new(out).lines();while let Ok(Some(line))=lines.next_line().await{if tx.send(line).await.is_err(){break}}});}
 if let Some(err)=child.stderr.take(){let tx=tx.clone();tokio::spawn(async move{let mut lines=BufReader::new(err).lines();while let Ok(Some(line))=lines.next_line().await{if tx.send(line).await.is_err(){break}}});}drop(tx);
 let result=tokio::time::timeout(Duration::from_secs(20),async{while let Some(line)=rx.recv().await{if let Some(url)=extract_url(&line,&provider){return Some(url)}}None}).await;
 let public_url=match result{Ok(Some(url))=>url,Ok(None)=>{let _=kill_group(pid,libc::SIGTERM);let _=child.wait().await;anyhow::bail!("{} exited before printing a public URL (check ngrok auth or cloudflared logs)",provider.binary())},Err(_)=>{let _=kill_group(pid,libc::SIGTERM);let _=tokio::time::timeout(Duration::from_secs(2),child.wait()).await;anyhow::bail!("{} did not produce a public URL within 20s",provider.binary())}};
 let info=TunnelInfo{port,provider:provider.clone(),public_url,pid,started_at:chrono::Utc::now()};
 state.tunnels.write().await.insert(port,info.clone());let _=state.events.send(Event::TunnelStarted(info.clone()));
 let shared=Arc::clone(&state);tokio::spawn(async move{let _=child.wait().await;let mut map=shared.tunnels.write().await;if map.get(&port).map(|t|t.pid)==Some(pid){map.remove(&port);let _=shared.events.send(Event::TunnelStopped{port});}});
 tracing::info!("tunnel started: port {port} → {} ({})",info.public_url,provider.as_str());Ok(info)
}
pub async fn stop_tunnel(state:Arc<SharedState>,port:u16)->anyhow::Result<()>{
 let info=state.tunnels.write().await.remove(&port).ok_or_else(||anyhow::anyhow!("no tunnel running on port {port}"))?;
 kill_group(info.pid,libc::SIGTERM)?;let _=state.events.send(Event::TunnelStopped{port});Ok(())
}
#[cfg(unix)]fn kill_group(pid:u32,sig:i32)->std::io::Result<()>{if unsafe{libc::kill(-(pid as i32),sig)}==0{return Ok(())}let e=std::io::Error::last_os_error();if e.raw_os_error()==Some(libc::ESRCH)&&unsafe{libc::kill(pid as i32,sig)}==0{return Ok(())}Err(e)}
#[cfg(not(unix))]fn kill_group(_pid:u32,_sig:i32)->std::io::Result<()>{Ok(())}
