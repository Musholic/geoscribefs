use crate::server::{GeoScribeFsManager, error::FsError};
use bytes::Bytes;
use std::io;
use tokio::{io::AsyncWriteExt, process::ChildStdout};
use tokio_stream::{Stream, StreamExt};

impl GeoScribeFsManager {
    pub async fn handle_snapshot(&self, volume_name: &str) -> Result<String, FsError> {
        let now = chrono::Utc::now()
            .format("%Y-%m-%d_%H-%M-%S%.3f")
            .to_string();

        self.get_volume_manager(volume_name)?
            .create_snapshot(&now)
            .await?;

        Ok(now)
    }

    pub async fn handle_restore(&self, volume_name: &str, date: &str) -> Result<(), FsError> {
        self.get_volume_manager(volume_name)?
            .restore_snapshot(date)
            .await?;

        Ok(())
    }

    pub async fn handle_list_snapshots(&self, volume_name: &str) -> Result<Vec<String>, FsError> {
        let snapshots = self
            .get_volume_manager(volume_name)?
            .list_snapshots()
            .await?;

        Ok(snapshots)
    }

    pub async fn handle_send_snapshot(&self, volume_name: &str) -> Result<ChildStdout, FsError> {
        let manager = self.get_volume_manager(volume_name)?;
        let snapshots = manager.list_snapshots().await?;
        let last_snapshot: Option<&str> = snapshots.last().map(|s| s.as_str());

        let snapshot_date = self.handle_snapshot(volume_name).await?;

        let mut send_proc = manager.send_snapshot_process(&snapshot_date, last_snapshot)?;

        let stdout = send_proc
            .stdout
            .take()
            .ok_or_else(|| FsError::IoOther("Failed to read send process stdout".to_string()))?;

        Ok(stdout)
    }

    /// Save the snapshot into the snapshots directory of the volume
    pub async fn handle_receive_snapshot(
        &self,
        volume_name: &str,
        mut chunks: impl Stream<Item = io::Result<Bytes>> + Send + Unpin,
    ) -> Result<(), FsError> {
        let mut child = self
            .get_volume_manager(volume_name)?
            .receive_snapshot_process()?;
        let mut stdin = child.stdin.take().ok_or_else(|| {
            FsError::IoOther(format!("no stdin for {volume_name} receive process"))
        })?;

        while let Some(chunk) = chunks.next().await {
            stdin.write_all(&chunk?).await?;
        }

        // Closing stdin is what lets the receive process finish
        drop(stdin);
        let status = child.wait().await?;

        if !status.success() {
            return Err(FsError::IoOther(format!(
                "receive process failed for volume {volume_name}"
            )));
        }

        Ok(())
    }
}
