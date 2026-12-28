use crate::model::PortEntry;
use crate::error::Result;

/// Any platform scanner implements this.
/// Linux uses /proc; macOS will shell out to lsof; Windows to netstat/Get-NetTCPConnection.
pub trait PortScanner: Send + Sync {
    fn scan(&self) -> Result<Vec<PortEntry>>;
    fn name(&self) -> &'static str;
}

pub mod procfs;
