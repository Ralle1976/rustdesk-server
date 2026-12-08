/// hbbs and hbbr derive extra listeners from their base port (port-1 for the NAT
/// test, port+2 for websocket), so a whole free neighborhood is reserved instead
/// of a single port.
///
/// The scan deliberately avoids the ephemeral range: Windows reserves large
/// blocks of it (WinNAT/Hyper-V) where a UDP bind is refused with EACCES even
/// though nothing is listening, so an ephemeral pick can be unusable.
pub fn reserve_ports() -> u16 {
    const BANDS: [u16; 3] = [21100, 30000, 40000];
    for band in BANDS {
        for port in band..band + 200 {
            if neighborhood_is_free(port) {
                return port;
            }
        }
    }
    panic!("no free port neighborhood found");
}

fn neighborhood_is_free(port: u16) -> bool {
    let Some(top) = port.checked_add(2) else {
        return false;
    };
    ((port - 1)..=top).all(|p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
        && std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok()
}
