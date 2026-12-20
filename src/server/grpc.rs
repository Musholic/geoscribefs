use bytes::Bytes;
use std::{io, pin::Pin, sync::Arc};
use tokio_stream::{Stream, StreamExt};
use tokio_util::io::ReaderStream;
use tonic::{Request, Response, Status, Streaming};

use crate::{
    proto::{
        AskWriteRequest, AskWriteResponse, ListSnapshotsRequest, ListSnapshotsResponse,
        ReceiveSnapshotRequest, ReceiveSnapshotResponse, RestoreRequest, RestoreResponse,
        SendSnapshotRequest, SendSnapshotResponse, SnapshotRequest, SnapshotResponse,
        StatusRequest, StatusResponse, WriteRequest, WriteResponse,
        geo_scribe_fs_service_server::GeoScribeFsService,
    },
    server::GeoScribeFsManager,
};

pub struct MyGeoScribeFsService {
    pub manager: Arc<GeoScribeFsManager>,
}

// Tonic Status error are large, so we allow clippy to ignore them
#[allow(clippy::result_large_err)]
#[tonic::async_trait]
impl GeoScribeFsService for MyGeoScribeFsService {
    type SendSnapshotStream =
        Pin<Box<dyn Stream<Item = Result<SendSnapshotResponse, Status>> + Send + 'static>>;

    async fn status(&self, _: Request<StatusRequest>) -> Result<Response<StatusResponse>, Status> {
        let status = self.manager.handle_status().await?;
        let mut out = format!("Addr: {}\n", status.self_addr);
        out.push_str("Connected to:\n");
        for peer in &status.peers {
            out.push_str(&format!("- {}\n", peer));
        }
        out.push_str("Volumes:\n");
        for volume in &status.volumes {
            out.push_str(&format!("- {}: {}\n", volume.name, volume.owner));
        }
        Ok(Response::new(StatusResponse { status: out }))
    }

    async fn write(
        &self,
        request: Request<WriteRequest>,
    ) -> Result<Response<WriteResponse>, Status> {
        let volume_name = request.into_inner().volume_name;
        let success = self.manager.handle_write(&volume_name).await?;
        Ok(Response::new(WriteResponse { success }))
    }

    async fn ask_write(
        &self,
        request: Request<AskWriteRequest>,
    ) -> Result<Response<AskWriteResponse>, Status> {
        let remote_addr = request
            .metadata()
            .get("address")
            .ok_or_else(|| Status::internal("No remote address"))?
            .to_str()
            .map_err(|_| Status::internal("Invalid remote address"))?
            .to_string();

        let volume_name = request.into_inner().volume_name;

        let can_write = self
            .manager
            .handle_ask_write(&volume_name, &remote_addr)
            .await?;

        Ok(Response::new(AskWriteResponse { can_write }))
    }

    async fn snapshot(
        &self,
        request: Request<SnapshotRequest>,
    ) -> Result<Response<SnapshotResponse>, Status> {
        let volume_name = request.into_inner().volume_name;
        let date = self.manager.handle_snapshot(&volume_name).await?;
        Ok(Response::new(SnapshotResponse {
            success: true,
            date,
        }))
    }

    async fn restore(
        &self,
        request: Request<RestoreRequest>,
    ) -> Result<Response<RestoreResponse>, Status> {
        let request = request.into_inner();
        let volume_name = request.volume_name;
        let date = request.date;
        self.manager.handle_restore(&volume_name, &date).await?;
        Ok(Response::new(RestoreResponse { success: true }))
    }

    async fn list_snapshots(
        &self,
        request: Request<ListSnapshotsRequest>,
    ) -> Result<Response<ListSnapshotsResponse>, Status> {
        let request = request.into_inner();
        let volume_name = request.volume_name;
        let snapshots = self.manager.handle_list_snapshots(&volume_name).await?;
        Ok(Response::new(ListSnapshotsResponse { snapshots }))
    }

    async fn send_snapshot(
        &self,
        request: Request<SendSnapshotRequest>,
    ) -> Result<Response<Self::SendSnapshotStream>, Status> {
        let request = request.into_inner();
        let volume_name = request.volume_name;
        let stdout = self.manager.handle_send_snapshot(&volume_name).await?;

        let stream = ReaderStream::new(stdout).map(|chunk| {
            chunk
                .map(|c| SendSnapshotResponse { data: c.to_vec() })
                .map_err(|e| tonic::Status::internal(e.to_string()))
        });

        Ok(Response::new(Box::pin(stream)))
    }

    async fn receive_snapshot(
        &self,
        request: Request<Streaming<ReceiveSnapshotRequest>>,
    ) -> Result<Response<ReceiveSnapshotResponse>, Status> {
        let volume_name = request
            .metadata()
            .get("volume_name")
            .ok_or_else(|| Status::internal("No volume name in metadata"))?
            .to_str()
            .map_err(|_| Status::internal("Invalid volume name in metadata"))?
            .to_string();

        let chunks = request.into_inner().map(|chunk| {
            chunk
                .map(|msg| Bytes::from(msg.data))
                .map_err(io::Error::other)
        });

        self.manager
            .handle_receive_snapshot(&volume_name, chunks)
            .await?;

        Ok(Response::new(ReceiveSnapshotResponse { success: true }))
    }
}
