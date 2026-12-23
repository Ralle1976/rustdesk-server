//! Rendezvous protocol helpers for the real-binary hbbs tests: the messages
//! the tests send and the UDP/TCP round trips they read back.
#![allow(dead_code)]

use hbb_common::{
    bytes::Bytes,
    bytes_codec::BytesCodec,
    futures_util::{sink::SinkExt, stream::StreamExt},
    protobuf::Message,
    rendezvous_proto::{
        register_pk_response, rendezvous_message, PunchHoleRequest, RegisterPeer, RegisterPk,
        RendezvousMessage, RequestRelay,
    },
    timeout,
    tokio::net::{TcpStream, UdpSocket},
    tokio_util::codec::Framed,
};
use std::net::SocketAddr;

/// Licence key of the servers under test. Without `-k` hbbs enforces a key it
/// generates at startup, so every punch-hole request would be refused.
pub const KEY: &str = "metrics-endpoint-test-key";

pub fn register_peer(id: &str) -> RendezvousMessage {
    let mut msg = RendezvousMessage::new();
    msg.set_register_peer(RegisterPeer {
        id: id.to_owned(),
        ..Default::default()
    });
    msg
}

pub fn register_pk(id: &str) -> RendezvousMessage {
    let mut msg = RendezvousMessage::new();
    msg.set_register_pk(RegisterPk {
        id: id.to_owned(),
        uuid: vec![7u8; 16].into(),
        pk: vec![9u8; 32].into(),
        ..Default::default()
    });
    msg
}

pub fn punch_hole(id: &str, licence_key: &str) -> RendezvousMessage {
    let mut msg = RendezvousMessage::new();
    msg.set_punch_hole_request(PunchHoleRequest {
        id: id.to_owned(),
        licence_key: licence_key.to_owned(),
        ..Default::default()
    });
    msg
}

pub fn request_relay(id: &str, uuid: &str) -> RendezvousMessage {
    let mut msg = RendezvousMessage::new();
    msg.set_request_relay(RequestRelay {
        id: id.to_owned(),
        uuid: uuid.to_owned(),
        ..Default::default()
    });
    msg
}

/// Sends `msg` to `addr` over UDP and returns the next message hbbs sends
/// back to that socket; unrelated datagrams are skipped.
pub async fn udp_roundtrip(
    socket: &UdpSocket,
    addr: SocketAddr,
    msg: &RendezvousMessage,
) -> RendezvousMessage {
    socket
        .send_to(&msg.write_to_bytes().unwrap(), addr)
        .await
        .unwrap();
    recv_udp(socket).await
}

/// Registers a peer's key over UDP and requires the server's OK: a refused
/// registration still leaves a placeholder behind that looks online.
pub async fn register_pk_ok(socket: &UdpSocket, addr: SocketAddr, id: &str) {
    let reply = udp_roundtrip(socket, addr, &register_pk(id)).await;
    match reply.union {
        Some(rendezvous_message::Union::RegisterPkResponse(response)) => assert!(
            response.result == register_pk_response::Result::OK.into(),
            "the key registration of {id} was refused: {response:?}"
        ),
        other => panic!("unexpected reply to the key registration of {id}: {other:?}"),
    }
}

pub async fn recv_udp(socket: &UdpSocket) -> RendezvousMessage {
    for _ in 0..5 {
        let mut buf = [0u8; 4096];
        let (n, _) = timeout(5_000, socket.recv_from(&mut buf))
            .await
            .expect("hbbs sent no udp message within 5s")
            .unwrap();
        if let Ok(parsed) = RendezvousMessage::parse_from_bytes(&buf[..n]) {
            return parsed;
        }
    }
    panic!("hbbs sent nothing parseable");
}

pub async fn framed_connect(addr: SocketAddr) -> Framed<TcpStream, BytesCodec> {
    connect(addr).await.unwrap()
}

async fn connect(addr: SocketAddr) -> Option<Framed<TcpStream, BytesCodec>> {
    let stream = TcpStream::connect(addr).await.ok()?;
    Some(Framed::new(stream, BytesCodec::new()))
}

/// Sends one message over TCP without waiting for a reply.
pub async fn send_frame(stream: &mut Framed<TcpStream, BytesCodec>, msg: &RendezvousMessage) {
    stream
        .send(frame(msg))
        .await
        .expect("hbbs closed the tcp connection");
}

fn frame(msg: &RendezvousMessage) -> Bytes {
    Bytes::from(msg.write_to_bytes().unwrap())
}

/// One message to `addr` on a fresh connection and the next framed reply
/// within `reply_ms`. `None` when any step fails, as it does while hbbs is
/// still starting.
pub async fn try_tcp_roundtrip(
    addr: SocketAddr,
    msg: &RendezvousMessage,
    reply_ms: u64,
) -> Option<RendezvousMessage> {
    let mut stream = connect(addr).await?;
    stream.send(frame(msg)).await.ok()?;
    let Ok(Some(Ok(bytes))) = timeout(reply_ms, stream.next()).await else {
        return None;
    };
    RendezvousMessage::parse_from_bytes(&bytes).ok()
}

/// Sends one message over TCP and returns the next framed reply.
pub async fn tcp_roundtrip(
    stream: &mut Framed<TcpStream, BytesCodec>,
    msg: &RendezvousMessage,
) -> RendezvousMessage {
    send_frame(stream, msg).await;
    let bytes = timeout(5_000, stream.next())
        .await
        .expect("hbbs sent no tcp reply within 5s")
        .unwrap()
        .unwrap();
    RendezvousMessage::parse_from_bytes(&bytes).unwrap()
}
