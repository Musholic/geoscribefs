use crate::server::{GeoScribeFsManager, error::FsError};

/// Domain view of the server: its address, its peers, and each volume's owner.
pub struct ServerStatus {
    pub self_addr: String,
    pub peers: Vec<String>,
    pub volumes: Vec<VolumeStatus>,
}

/// Owner of a single volume, as seen by this server.
pub struct VolumeStatus {
    pub name: String,
    pub owner: String,
}

impl GeoScribeFsManager {
    pub async fn handle_status(&self) -> Result<ServerStatus, FsError> {
        let volumes = self
            .volumes
            .read()
            .map_err(|e| FsError::LockPoisoned(e.to_string()))?;

        let volumes = volumes
            .iter()
            .map(|(name, volume)| VolumeStatus {
                name: name.clone(),
                owner: volume.owner.clone(),
            })
            .collect();

        Ok(ServerStatus {
            self_addr: self.self_addr.clone(),
            peers: self.peers.clone(),
            volumes,
        })
    }
}
