//! 识别流协议并完成连接握手，之后把原生 TCP 半流或 WebSocket 交还连接所有者。 / Negotiates stream protocols before handing native TCP halves or a WebSocket to the connection owner.

use std::io::Cursor;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, Chain, Join, join};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::{
    WebSocketStream, accept_async_with_config, tungstenite::protocol::WebSocketConfig,
};

use super::{ConnectionKind, MAX_FRAME_LEN, MAX_INNER_TOKEN_LEN, validate_connection_audience};
use crate::config::{EndpointAudience, EndpointProtocol};
use crate::transport::{INNER_HANDSHAKE_MAGIC, inner_token};

// 所有流协议的前导、HTTP 或内部认证共享一次预算，不因分片或协议选择重置。
// All stream preambles, HTTP and inner authentication share one budget without resetting on fragments/protocol choice.
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) type AcceptedWebSocket =
    WebSocketStream<Join<Chain<Cursor<[u8; 3]>, OwnedReadHalf>, OwnedWriteHalf>>;

pub(super) struct AcceptedTcp {
    pub(super) reader: OwnedReadHalf,
    pub(super) writer: OwnedWriteHalf,
    pub(super) kind: ConnectionKind,
    pub(super) first_frame_len: Option<usize>,
    /// 显式 `outer/tcp` 自定义增量分帧端点在握手期限内收到的原始前导字节（不作大端长度消费）。
    /// Raw initial preamble bytes received within the handshake deadline for custom-framer `outer/tcp` endpoints.
    pub(super) initial_bytes: Vec<u8>,
}

pub(super) enum AcceptedConnection {
    Tcp(AcceptedTcp),
    WebSocket(Box<AcceptedWebSocket>),
}

/// 完成连接协议握手（默认标准帧上限与标准分帧）；关闭的对端不会注册到 writer 表。
/// Negotiates the connection with standard framing; a closed peer never enters the writer map.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn accept_connection(
    stream: TcpStream,
    protocol: EndpointProtocol,
    audience: EndpointAudience,
) -> Result<Option<AcceptedConnection>> {
    accept_connection_with_options(stream, protocol, audience, MAX_FRAME_LEN, false).await
}

/// 完成连接协议握手，支持按外部编解码器配置自定义 WebSocket 帧上限与 `outer/tcp` 自定义分帧前导。
/// Negotiates the connection with per-endpoint WebSocket wire limits and optional custom TCP framer preamble handling.
pub(super) async fn accept_connection_with_options(
    stream: TcpStream,
    protocol: EndpointProtocol,
    audience: EndpointAudience,
    max_wire_frame_bytes: usize,
    uses_custom_tcp_framer: bool,
) -> Result<Option<AcceptedConnection>> {
    accept_until_with_options(
        stream,
        protocol,
        audience,
        Instant::now() + HANDSHAKE_TIMEOUT,
        max_wire_frame_bytes,
        uses_custom_tcp_framer,
    )
    .await
}

/// 全部流握手阶段消耗同一单调期限，超时后丢弃流。 / Shares one monotonic deadline across all stream handshake stages and drops the stream on timeout.
#[cfg(test)]
async fn accept_until(
    stream: TcpStream,
    protocol: EndpointProtocol,
    audience: EndpointAudience,
    deadline: Instant,
) -> Result<Option<AcceptedConnection>> {
    accept_until_with_options(stream, protocol, audience, deadline, MAX_FRAME_LEN, false).await
}

async fn accept_until_with_options(
    stream: TcpStream,
    protocol: EndpointProtocol,
    audience: EndpointAudience,
    deadline: Instant,
    max_wire_frame_bytes: usize,
    uses_custom_tcp_framer: bool,
) -> Result<Option<AcceptedConnection>> {
    timeout_at(
        deadline,
        negotiate_connection(
            stream,
            protocol,
            audience,
            max_wire_frame_bytes,
            uses_custom_tcp_framer,
        ),
    )
    .await
    .context("connection handshake timed out")?
}

/// 消费探测前缀后原样重放；等待分片时不重复 peek 已经可读的数据。 / Replays the consumed prefix and never polls an already-readable partial peek in a loop.
async fn negotiate_connection(
    mut stream: TcpStream,
    protocol: EndpointProtocol,
    audience: EndpointAudience,
    max_wire_frame_bytes: usize,
    uses_custom_tcp_framer: bool,
) -> Result<Option<AcceptedConnection>> {
    if uses_custom_tcp_framer {
        if protocol != EndpointProtocol::Tcp || audience != EndpointAudience::Outer {
            bail!("custom TCP incremental framer requires explicit outer/tcp endpoint");
        }
        let (mut reader, writer) = stream.into_split();
        // 在同一握手期限内等待首字节到达，避免空闲预连在 writer 注册前无限占位；
        // 上限不超过 MIN_PARTIAL_FRAME_BYTES(16)，保证合法最小 maxPartialFrameBytes 下的首包粘包不会误触上限。
        // Wait within the handshake budget for at least one preamble byte capped at MIN_PARTIAL_FRAME_BYTES (16)
        // so valid sticky packets under small maxPartialFrameBytes never overflow the initial buffer.
        let mut scratch = [0_u8; 16];
        let read = reader.read(&mut scratch).await?;
        if read == 0 {
            return Ok(None);
        }
        return Ok(Some(AcceptedConnection::Tcp(AcceptedTcp {
            reader,
            writer,
            kind: ConnectionKind::External,
            first_frame_len: None,
            initial_bytes: scratch[..read].to_vec(),
        })));
    }
    let mut prefix = Cursor::new([0_u8; 3]);
    prefix.set_position(3);
    let is_websocket = match protocol {
        EndpointProtocol::Tcp => false,
        EndpointProtocol::WebSocket => true,
        EndpointProtocol::Auto => {
            match stream.read_exact(prefix.get_mut()).await {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(error) => return Err(error.into()),
            }
            prefix.set_position(0);
            prefix.get_ref() == b"GET"
        }
        EndpointProtocol::Kcp => bail!("KCP requires a UDP listener"),
    };
    let (mut reader, writer) = stream.into_split();
    if is_websocket {
        validate_connection_audience(audience, ConnectionKind::External)?;
        let stream = join(prefix.chain(reader), writer);
        // 在载荷分配和分片重组阶段应用同一逻辑帧上限，而非接收完成后才拒绝。
        // Apply the logical frame bound during allocation/reassembly, before a full receive.
        let ws_limit = max_wire_frame_bytes.clamp(2, MAX_FRAME_LEN);
        let config = WebSocketConfig::default()
            .max_frame_size(Some(ws_limit))
            .max_message_size(Some(ws_limit));
        return Ok(Some(AcceptedConnection::WebSocket(Box::new(
            accept_async_with_config(stream, Some(config)).await?,
        ))));
    }
    let Some((kind, first_frame_len)) = read_raw_preamble(&mut prefix.chain(&mut reader)).await?
    else {
        return Ok(None);
    };
    validate_connection_audience(audience, kind)?;
    Ok(Some(AcceptedConnection::Tcp(AcceptedTcp {
        reader,
        writer,
        kind,
        first_frame_len,
        initial_bytes: Vec::new(),
    })))
}

/// 验证内部 TCP 凭据，或保留外部连接的第一帧长度。 / Validates inner TCP credentials or retains the first external frame length.
async fn read_raw_preamble(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<(ConnectionKind, Option<usize>)>> {
    let prefix = match reader.read_u32().await {
        Ok(prefix) => prefix,
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if prefix != INNER_HANDSHAKE_MAGIC {
        return Ok(Some((ConnectionKind::External, Some(prefix as usize))));
    }
    let token_len = reader.read_u16().await? as usize;
    if token_len == 0 || token_len > MAX_INNER_TOKEN_LEN {
        bail!("invalid inner handshake token length: {token_len}");
    }
    let mut token = vec![0_u8; token_len];
    reader.read_exact(&mut token).await?;
    if token != inner_token().as_bytes() {
        bail!("invalid inner handshake token");
    }
    Ok(Some((ConnectionKind::Internal, None)))
}

#[cfg(test)]
#[path = "handshake_tests.rs"]
mod tests;
