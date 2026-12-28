//! gRPC over HTTP/2, as far as one trusted client needs it: one message in, one message or a stream of them out.

use std::future::poll_fn;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use h2::RecvStream;
use h2::server::{Builder, Connection, SendResponse};
use http::{HeaderMap, HeaderValue, Request, Response};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;

use super::proto::{Malformed, Message};
use crate::exec::{Backlog, Waiting};

pub type Bytes = Cursor<Vec<u8>>;

/// The client's own bound on one message.
pub const MAX_MESSAGE: usize = 64 * 1024 * 1024;
/// How long a client may take to open the connection, or to send one request whole.
const RECEIVE: Duration = Duration::from_secs(60);
/// How long a client may take to receive one message.
const STALL: Duration = Duration::from_secs(60);
const CONTENT: &str = "application/grpc";

/// A gRPC status with its message: fixed text, never a value of the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(pub u8, pub &'static str);

impl From<Malformed> for Status {
    fn from(_: Malformed) -> Self {
        Self(3, "malformed request")
    }
}

/// Opens the server side of a connection. Every bound on what the client can make this process hold is set here.
pub async fn open<S: AsyncRead + AsyncWrite + Unpin>(io: S) -> Option<Connection<S, Bytes>> {
    let mut builder = Builder::new();
    builder
        .max_concurrent_streams(1024)
        .max_header_list_size(64 * 1024)
        .initial_window_size(1024 * 1024)
        .initial_connection_window_size(16 * 1024 * 1024)
        .max_send_buffer_size(1024 * 1024);
    timeout(RECEIVE, builder.handshake(io)).await.ok()?.ok()
}

/// The one message of a request, counted in `held` while it is used.
pub async fn read(
    request: Request<RecvStream>,
    held: &Arc<Backlog>,
) -> Result<Waiting<Vec<u8>>, Status> {
    const FULL: Status = Status(8, "too much waits to be read");
    let content = request.headers().get(http::header::CONTENT_TYPE);
    if request.method() != http::Method::POST
        || !content.is_some_and(|c| c.as_bytes().starts_with(CONTENT.as_bytes()))
    {
        return Err(Status(3, "not a gRPC request"));
    }
    let mut body = request.into_body();
    let receive = async {
        let mut message = held.admit(Vec::new(), 0).ok_or(FULL)?;
        while let Some(chunk) = body.data().await {
            let chunk = chunk.map_err(|_| Status(1, "the request ended early"))?;
            let _ = body.flow_control().release_capacity(chunk.len());
            if message.item.len() + chunk.len() > MAX_MESSAGE + 5 {
                return Err(Status(8, "the message is too large"));
            }
            if !message.grow(chunk.len()) {
                return Err(FULL);
            }
            message.item.extend_from_slice(&chunk);
        }
        Ok(message)
    };
    let mut held = timeout(RECEIVE, receive)
        .await
        .map_err(|_| Status(4, "the request took too long"))??;
    let message = &mut held.item;
    // One frame, not compressed, that is the whole body.
    let whole = message.first_chunk::<5>().is_some_and(|head| {
        head[0] == 0
            && u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize
                == message.len() - 5
    });
    if !whole {
        return Err(Status(3, "not one plain gRPC message"));
    }
    message.drain(..5);
    Ok(held)
}

fn head(status: Option<Status>) -> Option<Response<()>> {
    let mut response = Response::new(());
    let headers = response.headers_mut();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static(CONTENT),
    );
    if let Some(status) = status {
        *headers = trailers(status);
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static(CONTENT),
        );
    }
    Some(response)
}

fn trailers(status: Status) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert("grpc-status", HeaderValue::from(u16::from(status.0)));
    if !status.1.is_empty() {
        map.insert("grpc-message", HeaderValue::from_static(status.1));
    }
    map
}

/// A refused request: only a status.
pub fn refuse(mut respond: SendResponse<Bytes>, status: Status) {
    if let Some(response) = head(Some(status)) {
        let _ = respond.send_response(response, true);
    }
}

/// The answer to one request, as a stream of messages.
pub struct Answer(h2::SendStream<Bytes>);

/// Why an answer did not arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// The client gave it up, or the connection is gone.
    Reset,
    /// The client did not read it.
    Stalled,
}

impl Answer {
    pub fn start(mut respond: SendResponse<Bytes>) -> Result<Self, Gone> {
        let response = head(None).ok_or(Gone::Reset)?;
        respond
            .send_response(response, false)
            .map(Self)
            .map_err(|_| Gone::Reset)
    }

    pub async fn send(&mut self, message: &Message) -> Result<(), Gone> {
        self.send_if(message, || true).await
    }

    /// Sends the message unless `is_wanted` says no when its first byte could go.
    pub async fn send_if(
        &mut self,
        message: &Message,
        is_wanted: impl Fn() -> bool,
    ) -> Result<(), Gone> {
        let mut frame = Vec::with_capacity(message.0.len() + 5);
        frame.push(0);
        frame.extend_from_slice(&(message.0.len() as u32).to_be_bytes());
        frame.extend_from_slice(&message.0);
        let mut rest = frame.as_slice();
        let sending = async {
            while !rest.is_empty() {
                self.0.reserve_capacity(rest.len());
                let room = poll_fn(|cx| self.0.poll_capacity(cx)).await;
                let room = room.and_then(Result::ok).ok_or(Gone::Reset)?;
                if rest.len() == frame.len() && !is_wanted() {
                    self.0.reserve_capacity(0);
                    return Ok(());
                }
                let (now, later) = rest.split_at(room.min(rest.len()));
                if !now.is_empty() {
                    self.0
                        .send_data(Cursor::new(now.to_vec()), false)
                        .map_err(|_| Gone::Reset)?;
                }
                rest = later;
            }
            Ok(())
        };
        timeout(STALL, sending).await.unwrap_or(Err(Gone::Stalled))
    }

    /// Resolves when the client gives the answer up.
    pub async fn given_up(&mut self) {
        let _ = poll_fn(|cx| self.0.poll_reset(cx)).await;
    }

    pub fn finish(mut self, status: Status) {
        let _ = self.0.send_trailers(trailers(status));
    }
}

/// Answers a request with one message.
pub async fn reply(respond: SendResponse<Bytes>, message: &Message) -> Result<(), Gone> {
    let mut answer = Answer::start(respond)?;
    answer.send(message).await?;
    answer.finish(OK);
    Ok(())
}

pub const OK: Status = Status(0, "");
