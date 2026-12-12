//! The packet: the records an answer is built from and the text the lead model reads (47-10).

use super::ask::{Coverage, Packet, PacketItem};

/// A packet of `items` ordered newest first; `no_record` is set when there are none.
pub fn build(_items: Vec<PacketItem>, _coverage: Coverage) -> Packet {
    unimplemented!("47-10: build")
}

impl Packet {
    // [SOT:mem:packet] Header, one line and its quotes per record, the omitted count, then the closing instruction.
    pub fn render(&self, _budget_tokens: usize) -> String {
        unimplemented!("47-10: render")
    }
}
