//! Export the descriptor generated from the local engine schema set.
fn main() {
    let path = std::env::args().nth(1).expect("usage: descriptor OUTPUT");
    std::fs::write(path, corfedo_protocol::FILE_DESCRIPTOR_SET).expect("write descriptor");
}
