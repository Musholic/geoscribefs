use std::{sync::Arc, time::Duration};

use tokio::time::interval;
use tokio_util::io::ReaderStream;

use crate::{
    client::GeoScribeClient,
    server::{GeoScribeFsManager, VolumeConfig, error::FsError},
};

/// Pushes an incremental snapshot of each replicated volume to its configured
/// warm replicas on every tick of `interval`.
pub struct ReplicationScheduler {
    manager: Arc<GeoScribeFsManager>,
    /// Every configured volume, including those with no replicas; each
    /// carries the replica addresses it is pushed to.
    volumes: Vec<VolumeConfig>,
    /// How often snapshots are pushed to each replica.
    interval: Duration,
}

impl ReplicationScheduler {
    pub fn new(
        manager: Arc<GeoScribeFsManager>,
        volumes: Vec<VolumeConfig>,
        interval: Duration,
    ) -> Self {
        Self {
            manager,
            volumes,
            interval,
        }
    }

    /// Detaches the scheduling loop onto the current runtime.
    ///
    /// Failures are logged and skipped: the next tick retries with a fresh
    /// snapshot. The loop runs until the process exits, so its handle is
    /// deliberately not kept around.
    pub fn spawn(self) {
        tokio::spawn(self.run());
    }

    async fn run(self) {
        let mut ticker = interval(self.interval);
        loop {
            ticker.tick().await;
            for volume in &self.volumes {
                for addr in &volume.replicas {
                    if let Err(err) = self.push_snapshot(volume, addr).await {
                        tracing::warn!(
                            volume = %volume.path,
                            %addr,
                            %err,
                            "Failed to push snapshot to replica"
                        );
                    }
                }
            }
        }
    }

    async fn push_snapshot(&self, volume: &VolumeConfig, addr: &str) -> Result<(), FsError> {
        tracing::debug!(volume = %volume.path, %addr, "Pushing snapshot to replica");

        let mut client =
            GeoScribeClient::connect(addr.to_string(), self.manager.token.clone()).await?;
        let stdout = self.manager.handle_send_snapshot(&volume.name).await?;

        client
            .receive_snapshot(&volume.name, ReaderStream::new(stdout))
            .await?;

        Ok(())
    }
}
