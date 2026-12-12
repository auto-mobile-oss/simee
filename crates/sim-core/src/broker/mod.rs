//! The session broker's pure logic (docs/design/session-broker.md): receipts and their stats, the
//! requirement model (#3325), the release disposition ladder (#3326), crash-recovery decisions
//! (#3340); admission next (#3329).

pub mod disposition;
pub mod receipt;
pub mod recovery;
pub mod requirement;
