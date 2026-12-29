//! The file names of the state directory: a name that parses is formatted back as it was.
#![no_main]

use libfuzzer_sys::fuzz_target;
use evenkeel_core::spec::{HoldName, TicketId};
use evenkeel_core::wire::names::TicketName;

fuzz_target!(|name: &[u8]| {
    if let Some(id) = TicketId::parse(name) {
        assert_eq!(id.format().as_bytes(), name);
    }
    if let Some(ticket) = TicketName::parse(name) {
        assert_eq!(ticket.format().as_bytes(), name);
    }
    if let Some(hold) = HoldName::parse(name) {
        assert_eq!(hold.format().unwrap().as_bytes(), name);
    }
});
