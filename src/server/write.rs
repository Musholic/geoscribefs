use tonic::{Request, Status};

use crate::{
    proto::{AskWriteRequest, geo_scribe_fs_service_client::GeoScribeFsServiceClient},
    server::{GeoScribeFsManager, Volume, error::FsError},
};

impl GeoScribeFsManager {
    pub async fn handle_write(&self, volume_name: &str) -> Result<bool, FsError> {
        tracing::debug!("Writing to volume {}", volume_name);

        for peer in &self.peers {
            let channel = tonic::transport::Endpoint::from_shared(format!("http://{}", peer))?
                .connect()
                .await?;

            let token = self.token.clone();

            #[allow(clippy::result_large_err)]
            let mut client =
                GeoScribeFsServiceClient::with_interceptor(channel, move |mut req: Request<()>| {
                    let token_val = token
                        .parse()
                        .map_err(|_| Status::internal("Failed to parse authorization token"))?;
                    let addr_val = self
                        .self_addr
                        .parse()
                        .map_err(|_| Status::internal("Failed to parse self address"))?;

                    req.metadata_mut().insert("authorization", token_val);
                    req.metadata_mut().insert("address", addr_val);
                    Ok(req)
                });

            let ask_request = tonic::Request::new(AskWriteRequest {
                volume_name: volume_name.to_string(),
            });

            let response = client.ask_write(ask_request).await?.into_inner();

            if !response.can_write {
                return Err(FsError::DeniedWrite(peer.clone(), volume_name.to_string()));
            }
        }

        tracing::debug!("Volume {} can be written to", volume_name);
        let mut volumes = self
            .volumes
            .write()
            .map_err(|e| FsError::LockPoisoned(e.to_string()))?;

        let volume = volumes
            .get_mut(volume_name)
            .ok_or_else(|| FsError::not_found(volume_name))?;

        volume.owner = self.self_addr.clone();

        Ok(true)
    }

    pub async fn handle_ask_write(
        &self,
        volume_name: &str,
        remote_addr: &str,
    ) -> Result<bool, FsError> {
        let new_owner = remote_addr.to_string();

        self.volumes
            .write()
            .map_err(|e| FsError::LockPoisoned(e.to_string()))?
            .entry(volume_name.to_string())
            .and_modify(|volume| volume.owner = new_owner.clone())
            .or_insert(Volume {
                owner: new_owner,
                manager: None,
            });

        if let Ok(m) = self.get_volume_manager(volume_name) {
            m.mount().await?;
        }

        Ok(true)
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use std::sync::Arc;

    use crate::{server::GeoScribeFsManager, volume_manager::MockVolumeManager};

    #[tokio::test]
    async fn ask_write_grants_permission_and_mutates_ownership() {
        let mut mock = MockVolumeManager::new();
        mock.expect_volume_name()
            .times(1)
            .returning(|| "vol-a".to_string());
        mock.expect_mount().times(1).returning(|| Ok(()));

        let manager =
            GeoScribeFsManager::new("127.0.0.1:50051".to_string(), vec![], "token".to_string());
        manager
            .register_volume(Arc::new(mock))
            .expect("registration should succeed");

        let can_write = manager
            .handle_ask_write("vol-a", "10.0.0.2:9000")
            .await
            .expect("ask-write should succeed");
        assert!(can_write, "ask-write should grant write permission");

        let status = manager
            .handle_status()
            .await
            .expect("status should succeed");
        let owner = &status
            .volumes
            .iter()
            .find(|volume| volume.name == "vol-a")
            .expect("vol-a should be listed in status")
            .owner;
        assert_eq!(owner, "10.0.0.2:9000");
    }
}
