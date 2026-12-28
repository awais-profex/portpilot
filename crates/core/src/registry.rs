use crate::model::{Lease, LeaseState, Project, ProjectRef};
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json;
use std::path::Path;
use uuid::Uuid;

pub struct Registry {
    conn: Connection,
}

impl Registry {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        let reg = Self { conn };
        reg.migrate()?;
        Ok(reg)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                root TEXT NOT NULL UNIQUE,
                expected_ports TEXT NOT NULL DEFAULT '[]',
                last_command TEXT,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS leases (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                port INTEGER NOT NULL,
                expires_at TEXT NOT NULL
            );
        "#)?;
        self.migrate_leases()?;
        Ok(())
    }

    /// Layer-1 schema migration — adds state/created_at if the table exists without them.
    fn migrate_leases(&self) -> Result<()> {
        let cols: Vec<String> = self
            .conn
            .prepare("SELECT name FROM pragma_table_info('leases')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(|r| r.ok())
            .collect();
        if !cols.iter().any(|c| c == "state") {
            self.conn
                .execute("ALTER TABLE leases ADD COLUMN state TEXT NOT NULL DEFAULT 'pending'", [])?;
        }
        if !cols.iter().any(|c| c == "created_at") {
            self.conn.execute(
                "ALTER TABLE leases ADD COLUMN created_at TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !cols.iter().any(|c| c == "pid") {
            self.conn.execute("ALTER TABLE leases ADD COLUMN pid INTEGER", [])?;
        }
        if !cols.iter().any(|c| c == "command") {
            self.conn.execute("ALTER TABLE leases ADD COLUMN command TEXT", [])?;
        }
        if !cols.iter().any(|c| c == "docker_container") {
            self.conn.execute("ALTER TABLE leases ADD COLUMN docker_container TEXT", [])?;
        }
        Ok(())
    }

    /// Upsert on first sight — called by watcher.
    pub fn ensure_project(&self, p: &ProjectRef) -> Result<Project> {
        if let Some(existing) = self.get_by_root(&p.root)? {
            return Ok(existing);
        }
        let proj = Project {
            id: p.id.clone(),
            name: p.name.clone(),
            root: p.root.clone(),
            expected_ports: vec![],
            last_command: None,
            created_at: Utc::now(),
        };
        self.conn.execute(
            "INSERT INTO projects (id, name, root, expected_ports, created_at) VALUES (?1,?2,?3,?4,?5)",
            params![
                proj.id,
                proj.name,
                proj.root,
                "[]",
                proj.created_at.to_rfc3339()
            ],
        )?;
        Ok(proj)
    }

    pub fn get_by_root(&self, root: &str) -> Result<Option<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,name,root,expected_ports,last_command,created_at FROM projects WHERE root=?1"
        )?;
        let mut rows = stmt.query([root])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                root: row.get(2)?,
                expected_ports: serde_json::from_str(&row.get::<_, String>(3)?)?,
                last_command: row.get(4)?,
                created_at: chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(5)?)?
                    .with_timezone(&Utc),
            }))
        } else {
            Ok(None)
        }
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,name,root,expected_ports,last_command,created_at FROM projects ORDER BY name"
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (id, name, root, ports_json, last_cmd, created_s) = r?;
            out.push(Project {
                id,
                name,
                root,
                expected_ports: serde_json::from_str(&ports_json).unwrap_or_default(),
                last_command: last_cmd,
                created_at: chrono::DateTime::parse_from_rfc3339(&created_s)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        Ok(out)
    }

    /// Replace the stored expected-port list for a registered project.
    pub fn set_expected_ports(&self, project_id: &str, ports: &[u16]) -> Result<()> {
        let json = serde_json::to_string(ports)?;
        self.conn.execute(
            "UPDATE projects SET expected_ports = ?1 WHERE id = ?2",
            params![json, project_id],
        )?;
        Ok(())
    }

    pub fn create_lease(
        &self,
        project_id: &str,
        port: u16,
        ttl_secs: i64,
        command: Option<String>,
        docker_container: Option<String>,
    ) -> Result<Lease> {
        let now = Utc::now();
        let lease = Lease {
            id: Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            port,
            pid: None,
            command,
            docker_container,
            state: LeaseState::Pending,
            created_at: now,
            expires_at: now + chrono::Duration::seconds(ttl_secs),
        };
        self.conn.execute(
            "INSERT INTO leases (id,project_id,port,pid,command,docker_container,state,created_at,expires_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                lease.id,
                lease.project_id,
                lease.port,
                lease.pid,
                lease.command,
                lease.docker_container,
                serde_json::to_string(&lease.state)?.trim_matches('"'),
                lease.created_at.to_rfc3339(),
                lease.expires_at.to_rfc3339(),
            ],
        )?;
        Ok(lease)
    }

    pub fn list_leases(&self) -> Result<Vec<Lease>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,project_id,port,pid,command,docker_container,state,created_at,expires_at FROM leases",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u16>(2)?,
                row.get::<_, Option<u32>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, project_id, port, pid, command, docker_container, state_s, created_s, expires_s) = row?;
            let state = match state_s.trim_matches('"') {
                "active" => LeaseState::Active,
                _ => LeaseState::Pending,
            };
            out.push(Lease {
                id,
                project_id,
                port,
                pid,
                command,
                docker_container,
                state,
                created_at: chrono::DateTime::parse_from_rfc3339(&created_s)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                expires_at: chrono::DateTime::parse_from_rfc3339(&expires_s)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        Ok(out)
    }

    /// Register a port that is already bound by a Docker container.
    pub fn create_active_lease(
        &self,
        project_id: &str,
        port: u16,
        command: Option<String>,
        docker_container: Option<String>,
    ) -> Result<Lease> {
        let now = Utc::now();
        let lease = Lease {
            id: Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            port,
            pid: None,
            command,
            docker_container,
            state: LeaseState::Active,
            created_at: now,
            expires_at: now + chrono::Duration::days(365),
        };
        self.conn.execute(
            "INSERT INTO leases (id,project_id,port,pid,command,docker_container,state,created_at,expires_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                lease.id,
                lease.project_id,
                lease.port,
                lease.pid,
                lease.command,
                lease.docker_container,
                serde_json::to_string(&lease.state)?.trim_matches('"'),
                lease.created_at.to_rfc3339(),
                lease.expires_at.to_rfc3339(),
            ],
        )?;
        Ok(lease)
    }

    pub fn set_lease_pid(&self, id: &str, pid: u32) -> Result<()> {
        self.conn.execute("UPDATE leases SET pid=?1 WHERE id=?2", params![pid, id])?;
        Ok(())
    }

    pub fn list_leases_for_project(&self, project_id: &str) -> Result<Vec<Lease>> {
        Ok(self.list_leases()?.into_iter().filter(|l| l.project_id == project_id).collect())
    }

    pub fn set_lease_state(&self, id: &str, state: &LeaseState) -> Result<()> {
        let s = serde_json::to_string(state)?.trim_matches('"').to_string();
        self.conn.execute("UPDATE leases SET state=?1 WHERE id=?2", params![s, id])?;
        Ok(())
    }

    pub fn delete_lease(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM leases WHERE id=?1", params![id])?;
        Ok(())
    }
}
