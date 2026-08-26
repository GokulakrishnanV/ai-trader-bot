use sqlx::{SqlitePool, Row};
use std::path::{Path, PathBuf};
use std::fs;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::File;
use chrono::{Utc, TimeDelta};
use serde::Serialize;
use tracing::{info, warn, error};

#[derive(Serialize)]
struct TickRow {
    pair: String,
    price: String,
    timestamp_secs: i64,
}

pub struct DataArchiver {
    pool: SqlitePool,
    archive_dir: PathBuf,
}

impl DataArchiver {
    pub fn new(pool: SqlitePool, archive_dir: impl AsRef<Path>) -> Self {
        let path = archive_dir.as_ref().to_path_buf();
        if !path.exists() {
            if let Err(e) = fs::create_dir_all(&path) {
                error!("Failed to create archive directory: {}", e);
            }
        }
        Self {
            pool,
            archive_dir: path,
        }
    }

    /// Exports ticks older than `cutoff_ts` to a gzipped CSV and deletes them from SQLite.
    pub async fn archive_historical_data(&self, cutoff_ts: i64) -> Result<(), sqlx::Error> {
        // 1. Fetch distinct pairs that have old data
        let pairs_res = sqlx::query("SELECT DISTINCT pair FROM ticks WHERE timestamp_secs < ?")
            .bind(cutoff_ts)
            .fetch_all(&self.pool)
            .await?;

        for row in pairs_res {
            let pair: String = row.get("pair");

            // Fetch the old ticks for this pair
            let ticks_res = sqlx::query("SELECT pair, price, timestamp_secs FROM ticks WHERE pair = ? AND timestamp_secs < ? ORDER BY timestamp_secs ASC")
                .bind(&pair)
                .bind(cutoff_ts)
                .fetch_all(&self.pool)
                .await?;

            if ticks_res.is_empty() {
                continue;
            }

            let start_ts: i64 = ticks_res.first().unwrap().get("timestamp_secs");
            let end_ts: i64 = ticks_res.last().unwrap().get("timestamp_secs");
            
            let safe_pair = pair.replace("/", "_");
            let filename = format!("{}_{}_{}.csv.gz", safe_pair, start_ts, end_ts);
            let filepath = self.archive_dir.join(&filename);

            info!("Archiving {} old ticks for {} to {:?}", ticks_res.len(), pair, filepath);

            let mut tx = self.pool.begin().await?;

            // Write to gzip CSV
            let file = match File::create(&filepath) {
                Ok(f) => f,
                Err(e) => {
                    error!("Failed to create archive file {:?}: {}", filepath, e);
                    continue; // rollback tx implicitly
                }
            };

            let encoder = GzEncoder::new(file, Compression::default());
            let mut wtr = csv::Writer::from_writer(encoder);

            let mut success = true;
            for r in ticks_res {
                let tick_row = TickRow {
                    pair: r.get("pair"),
                    price: r.get("price"),
                    timestamp_secs: r.get("timestamp_secs"),
                };
                if let Err(e) = wtr.serialize(tick_row) {
                    error!("Failed to serialize tick row: {}", e);
                    success = false;
                    break;
                }
            }

            if !success || wtr.flush().is_err() {
                error!("Failed to flush archive writer, aborting transaction for {}", pair);
                if filepath.exists() {
                    let _ = fs::remove_file(filepath);
                }
                continue; // rollback
            }

            // Drop writer to finish gzip stream
            drop(wtr);

            // Delete from DB
            sqlx::query("DELETE FROM ticks WHERE pair = ? AND timestamp_secs < ?")
                .bind(&pair)
                .bind(cutoff_ts)
                .execute(&mut *tx)
                .await?;

            tx.commit().await?;
            info!("Successfully archived and deleted old ticks for {}", pair);
        }

        Ok(())
    }

    /// Scans the archive directory and deletes files older than retention_days.
    pub fn prune_old_archives(&self, retention_days: i64) -> Result<(), std::io::Error> {
        let cutoff_time = Utc::now() - TimeDelta::try_days(retention_days).unwrap();

        for entry in fs::read_dir(&self.archive_dir)? {
            let entry = entry?;
            let path = entry.path();
            
            if path.is_file() {
                if let Some(ext) = path.extension() {
                    if ext == "gz" {
                        let metadata = entry.metadata()?;
                        if let Ok(modified) = metadata.modified() {
                            let modified_dt: chrono::DateTime<chrono::Utc> = modified.into();
                            if modified_dt < cutoff_time {
                                info!("Pruning old archive file: {:?}", path);
                                if let Err(e) = fs::remove_file(&path) {
                                    warn!("Failed to delete old archive {:?}: {}", path, e);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_archiving_and_pruning() {
        let dir = tempdir().unwrap();
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS ticks (
                pair TEXT NOT NULL,
                price TEXT NOT NULL,
                timestamp_secs INTEGER NOT NULL
            )"
        )
        .execute(&pool)
        .await
        .unwrap();

        let now = Utc::now().timestamp();
        let cutoff = now - 100;

        // Insert old tick
        sqlx::query("INSERT INTO ticks (pair, price, timestamp_secs) VALUES (?, ?, ?)")
            .bind("WETH/USDC")
            .bind("2500.0")
            .bind(cutoff - 10)
            .execute(&pool)
            .await
            .unwrap();

        // Insert new tick
        sqlx::query("INSERT INTO ticks (pair, price, timestamp_secs) VALUES (?, ?, ?)")
            .bind("WETH/USDC")
            .bind("2600.0")
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();

        let archiver = DataArchiver::new(pool.clone(), dir.path());
        
        // Archive
        archiver.archive_historical_data(cutoff).await.unwrap();

        // Verify old tick is gone
        let count: (i64,) = sqlx::query_as("SELECT count(*) FROM ticks WHERE timestamp_secs < ?")
            .bind(cutoff)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count.0, 0);

        // Verify new tick is still there
        let count: (i64,) = sqlx::query_as("SELECT count(*) FROM ticks WHERE timestamp_secs >= ?")
            .bind(cutoff)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count.0, 1);

        // Verify file exists
        let mut file_count = 0;
        for entry in fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() && entry.path().extension().map_or(false, |e| e == "gz") {
                file_count += 1;
            }
        }
        assert_eq!(file_count, 1);

        // Try pruning with 0 days (will delete because modification time is roughly now)
        archiver.prune_old_archives(0).unwrap();

        let mut file_count_after = 0;
        for entry in fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() && entry.path().extension().map_or(false, |e| e == "gz") {
                file_count_after += 1;
            }
        }
        // Since we prune older than "now - 0 days", it might be exact match. Let's prune -1 days (future) to ensure deletion.
        archiver.prune_old_archives(-1).unwrap();

        let mut file_count_after = 0;
        for entry in fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() && entry.path().extension().map_or(false, |e| e == "gz") {
                file_count_after += 1;
            }
        }
        assert_eq!(file_count_after, 0);
    }
}
