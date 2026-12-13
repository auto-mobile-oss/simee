//! What `simee-api-stream` asks of this crate (#1656): the session it calls through ([`Ctx`]).
//! The stream methods sit below this crate, so what they read of a session is a trait they take
//! and this module fills in.

use sim_api_core::Methods;
use sim_api_stream::Ctx;

use crate::methods::Session;

impl Ctx for Session {
    fn device_set(&self) -> Result<Option<String>, String> {
        self.ios.set()
    }

    fn input_session() -> Box<dyn Methods> {
        Box::new(Session::default())
    }
}
