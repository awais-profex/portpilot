use chrono::{DateTime,Utc};
use serde::{Deserialize,Serialize};
use std::process::{Command,Stdio};
#[derive(Debug,Clone,Serialize,Deserialize,PartialEq,Eq)]
#[serde(rename_all="lowercase")]
pub enum TunnelProvider{Cloudflared,Ngrok}
impl TunnelProvider{
 pub fn as_str(&self)->&'static str{match self{Self::Cloudflared=>"cloudflared",Self::Ngrok=>"ngrok"}}
 pub fn from_str(s:&str)->Option<Self>{match s.to_ascii_lowercase().as_str(){"cloudflared"|"cloudflare"=>Some(Self::Cloudflared),"ngrok"=>Some(Self::Ngrok),_=>None}}
 pub fn binary(&self)->&'static str{self.as_str()}
 pub fn url_marker(&self)->&'static str{match self{Self::Cloudflared=>".trycloudflare.com",Self::Ngrok=>".ngrok"}}
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct TunnelInfo{pub port:u16,pub provider:TunnelProvider,pub public_url:String,pub pid:u32,pub started_at:DateTime<Utc>}
pub fn is_provider_available(p:&TunnelProvider)->bool{let args:&[&str]=match p{TunnelProvider::Cloudflared=>&["--version"],TunnelProvider::Ngrok=>&["version"]};Command::new(p.binary()).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s|s.success()).unwrap_or(false)}
pub fn pick_provider(requested:Option<&str>)->Result<TunnelProvider,String>{
 if let Some(name)=requested{let p=TunnelProvider::from_str(name).ok_or_else(||format!("unknown provider '{name}' (use cloudflared or ngrok)"))?;if !is_provider_available(&p){return Err(format!("{} binary not found in PATH",p.binary()))}return Ok(p)}
 if is_provider_available(&TunnelProvider::Cloudflared){return Ok(TunnelProvider::Cloudflared)}
 if is_provider_available(&TunnelProvider::Ngrok){return Ok(TunnelProvider::Ngrok)}
 Err("no tunnel provider available (install cloudflared or ngrok)".into())
}
pub fn extract_url(line:&str,p:&TunnelProvider)->Option<String>{
 let marker=p.url_marker();let mut offset=0;
 while let Some(rel)=line.get(offset..)?.find("https://"){let start=offset+rel;let rest=&line[start..];let end=rest.find(char::is_whitespace).unwrap_or(rest.len());let url=rest[..end].trim_end_matches(|c:char|matches!(c,','|'.'|';'|':'|'"'|')'|']'|'}')).trim_end_matches('/');if url.len()>8+marker.len()&&url.contains(marker){return Some(url.to_owned())}offset=start+8;}
 None
}
#[cfg(test)]mod tests{use super::*;#[test]fn extracts_cloudflared(){assert_eq!(extract_url("https://abc.trycloudflare.com |",&TunnelProvider::Cloudflared).as_deref(),Some("https://abc.trycloudflare.com"));}#[test]fn extracts_ngrok(){assert_eq!(extract_url("Forwarding https://abc.ngrok-free.app -> localhost",&TunnelProvider::Ngrok).as_deref(),Some("https://abc.ngrok-free.app"));}#[test]fn rejects_wrong_provider(){assert_eq!(extract_url("https://abc.trycloudflare.com",&TunnelProvider::Ngrok),None);}}
