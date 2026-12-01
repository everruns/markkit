//! PostgreSQL is the distributed queue; SQLite is local development only.
//! Claims and every mutation are fenced by a live lease. Cancellation clears
//! that lease, including while a worker is blocked in an external model call.
use crate::{Failure, LEASE_SECONDS, Result, config::JobConfig, now};
use sqlx::{
    AnyPool, Row,
    any::{AnyPoolOptions, AnyRow},
};
use std::{sync::Once, time::Duration};

#[derive(Clone)]
pub struct Queue {
    pool: AnyPool,
    postgres: bool,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub tenant: String,
    pub config: String,
    pub status: String,
    pub pool: String,
    pub attempts: i64,
    pub lease: Option<String>,
    pub error: Option<String>,
    pub result_key: Option<String>,
    pub progress: i64,
    pub page_count: i64,
}

fn integer(row: &AnyRow, name: &str) -> Result<i64> {
    row.try_get(name)
        .or_else(|_| row.try_get::<i32, _>(name).map(i64::from))
        .map_err(|_| Failure("invalid_job_record"))
}
impl Job {
    fn read(row: AnyRow) -> Result<Self> {
        Ok(Self {
            id: row
                .try_get("id")
                .map_err(|_| Failure("invalid_job_record"))?,
            tenant: row
                .try_get("tenant")
                .map_err(|_| Failure("invalid_job_record"))?,
            config: row
                .try_get("config")
                .map_err(|_| Failure("invalid_job_record"))?,
            status: row
                .try_get("status")
                .map_err(|_| Failure("invalid_job_record"))?,
            pool: row
                .try_get("pool")
                .map_err(|_| Failure("invalid_job_record"))?,
            attempts: integer(&row, "attempts")?,
            lease: row
                .try_get("lease")
                .map_err(|_| Failure("invalid_job_record"))?,
            error: row
                .try_get("error")
                .map_err(|_| Failure("invalid_job_record"))?,
            result_key: row
                .try_get("result_key")
                .map_err(|_| Failure("invalid_job_record"))?,
            progress: integer(&row, "progress")?,
            page_count: integer(&row, "page_count")?,
        })
    }
    pub fn producer(&self) -> Result<JobConfig> {
        serde_json::from_str(&self.config).map_err(|_| Failure("invalid_job_profile"))
    }
}

impl Queue {
    pub async fn connect(url: &str) -> Result<Self> {
        static DRIVERS: Once = Once::new();
        DRIVERS.call_once(sqlx::any::install_default_drivers);
        let postgres = url.starts_with("postgres://") || url.starts_with("postgresql://");
        if !postgres && !url.starts_with("sqlite:") {
            return Err(Failure("invalid_database_url"));
        }
        let url = if !postgres && !url.contains(":memory:") && !url.contains("mode=") {
            format!("{url}{}mode=rwc", if url.contains('?') { "&" } else { "?" })
        } else {
            url.to_owned()
        };
        let pool = AnyPoolOptions::new()
            .max_connections(if url.contains(":memory:") { 1 } else { 8 })
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(move |connection, _| {
                Box::pin(async move {
                    if !postgres {
                        sqlx::query("PRAGMA busy_timeout=30000")
                            .execute(&mut *connection)
                            .await?;
                        sqlx::query("PRAGMA journal_mode=WAL")
                            .execute(&mut *connection)
                            .await?;
                        sqlx::query("PRAGMA synchronous=FULL")
                            .execute(&mut *connection)
                            .await?;
                    }
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .map_err(|_| Failure("database_unavailable"))?;
        let mut tx = pool
            .begin()
            .await
            .map_err(|_| Failure("database_unavailable"))?;
        if postgres {
            sqlx::query("SELECT pg_advisory_xact_lock(610338401)")
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure("database_unavailable"))?;
        }
        sqlx::query("CREATE TABLE IF NOT EXISTS document_conversion_jobs (id TEXT PRIMARY KEY,tenant TEXT NOT NULL,config TEXT NOT NULL,status TEXT NOT NULL,pool TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,lease TEXT,lease_until DOUBLE PRECISION,available DOUBLE PRECISION NOT NULL DEFAULT 0,created DOUBLE PRECISION NOT NULL,error TEXT,result_key TEXT,progress INTEGER NOT NULL DEFAULT 0,page_count INTEGER NOT NULL DEFAULT 0)")
            .execute(&mut *tx).await.map_err(|_| Failure("database_unavailable"))?;
        sqlx::query("CREATE INDEX IF NOT EXISTS document_conversion_due ON document_conversion_jobs(pool,status,created)").execute(&mut *tx).await.map_err(|_| Failure("database_unavailable"))?;
        tx.commit()
            .await
            .map_err(|_| Failure("database_unavailable"))?;
        Ok(Self { pool, postgres })
    }
    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|_| Failure("database_unavailable"))
    }
    pub async fn insert(&self, id: &str, tenant: &str, config: &str) -> Result<Job> {
        sqlx::query("INSERT INTO document_conversion_jobs(id,tenant,config,status,pool,created) VALUES($1,$2,$3,'pending','cpu',$4) ON CONFLICT(id) DO NOTHING")
            .bind(id).bind(tenant).bind(config).bind(now()).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?;
        self.get(tenant, id)
            .await?
            .ok_or(Failure("job_unavailable"))
    }
    pub async fn get(&self, tenant: &str, id: &str) -> Result<Option<Job>> {
        sqlx::query("SELECT * FROM document_conversion_jobs WHERE tenant=$1 AND id=$2")
            .bind(tenant)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| Failure("database_unavailable"))?
            .map(Job::read)
            .transpose()
    }
    pub async fn claim(&self, pool: &str) -> Result<Option<Job>> {
        if !matches!(pool, "cpu" | "gpu") {
            return Err(Failure("invalid_worker_pool"));
        }
        let clock = now();
        let lease = uuid::Uuid::new_v4().simple().to_string();
        // Both statements are literals; all external values are bound.
        let sql = if self.postgres {
            "UPDATE document_conversion_jobs SET status='running',lease=$4,lease_until=$5,attempts=attempts+1 WHERE id=(SELECT id FROM document_conversion_jobs WHERE pool=$1 AND available<=$2 AND (status='pending' OR (status='running' AND lease_until<$3)) ORDER BY created LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING *"
        } else {
            "UPDATE document_conversion_jobs SET status='running',lease=$4,lease_until=$5,attempts=attempts+1 WHERE id=(SELECT id FROM document_conversion_jobs WHERE pool=$1 AND available<=$2 AND (status='pending' OR (status='running' AND lease_until<$3)) ORDER BY created LIMIT 1) RETURNING *"
        };
        sqlx::query(sql)
            .bind(pool)
            .bind(clock)
            .bind(clock)
            .bind(lease)
            .bind(clock + LEASE_SECONDS)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| Failure("database_unavailable"))?
            .map(Job::read)
            .transpose()
    }
    pub async fn cancel(&self, tenant: &str, id: &str) -> Result<()> {
        sqlx::query("UPDATE document_conversion_jobs SET status='cancelled',lease=NULL WHERE id=$1 AND tenant=$2 AND status IN ('pending','running')")
            .bind(id).bind(tenant).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?;
        Ok(())
    }
    pub async fn heartbeat(&self, job: &Job) -> Result<()> {
        let rows=sqlx::query("UPDATE document_conversion_jobs SET lease_until=$1 WHERE id=$2 AND lease=$3 AND status='running' AND lease_until>$4")
            .bind(now()+LEASE_SECONDS).bind(&job.id).bind(&job.lease).bind(now()).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?.rows_affected();
        fenced(rows)
    }
    pub async fn checkpoint(&self, job: &Job, progress: i64, page_count: i64) -> Result<()> {
        let rows=sqlx::query("UPDATE document_conversion_jobs SET progress=$1,page_count=$2 WHERE id=$3 AND lease=$4 AND status='running' AND lease_until>$5")
            .bind(progress).bind(page_count).bind(&job.id).bind(&job.lease).bind(now()).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?.rows_affected();
        fenced(rows)
    }
    pub async fn route_gpu(&self, job: &Job, page_count: i64) -> Result<()> {
        let rows=sqlx::query("UPDATE document_conversion_jobs SET status='pending',pool='gpu',lease=NULL,attempts=0,progress=0,page_count=$1 WHERE id=$2 AND lease=$3 AND status='running' AND lease_until>$4")
            .bind(page_count).bind(&job.id).bind(&job.lease).bind(now()).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?.rows_affected();
        fenced(rows)
    }
    pub async fn complete(&self, job: &Job, key: &str, page_count: i64) -> Result<()> {
        let rows=sqlx::query("UPDATE document_conversion_jobs SET status='ready',error=NULL,result_key=$1,page_count=$2 WHERE id=$3 AND lease=$4 AND status='running' AND lease_until>$5")
            .bind(key).bind(page_count).bind(&job.id).bind(&job.lease).bind(now()).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?.rows_affected();
        fenced(rows)
    }
    pub async fn fail(&self, job: &Job, error: Failure) -> Result<()> {
        let terminal = job.attempts >= 3;
        let rows=sqlx::query("UPDATE document_conversion_jobs SET status=$1,error=$2,available=$3 WHERE id=$4 AND lease=$5 AND status='running' AND lease_until>$6")
            .bind(if terminal{"failed"}else{"pending"}).bind(error.0).bind(now()+(5.*2f64.powi(job.attempts.clamp(0,6) as i32)).min(300.))
            .bind(&job.id).bind(&job.lease).bind(now()).execute(&self.pool).await.map_err(|_|Failure("database_unavailable"))?.rows_affected();
        fenced(rows)
    }
}
fn fenced(rows: u64) -> Result<()> {
    if rows == 1 {
        Ok(())
    } else {
        Err(Failure("job_lease_lost"))
    }
}
