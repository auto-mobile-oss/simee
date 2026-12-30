//! Which renderer draws a scene take or picture (#3888): the one a call asks for (`renderer`:
//! `auto`, `gpu` or `software`) and what the process has (a GPU renderer registered or not, ready
//! or not), decided as pure logic so every rule is tested without a GPU.
//!
//! `software` always draws in software. `gpu` needs a ready GPU renderer, else it is handed to
//! the desktop's process or refused. `auto` takes the GPU renderer when it is ready and the take
//! can use it, else draws in software and says why. A take never switches renderers partway.

use std::fmt;

/// What a call asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Request {
    #[default]
    Auto,
    Gpu,
    Software,
}

impl Request {
    pub fn parse(name: &str) -> Result<Request, String> {
        match name {
            "auto" => Ok(Request::Auto),
            "gpu" => Ok(Request::Gpu),
            "software" => Ok(Request::Software),
            other => Err(format!("unknown renderer \"{other}\"; it is auto, gpu or software")),
        }
    }
}

/// The renderer that draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Gpu,
    Software,
}

impl Pick {
    pub fn name(self) -> &'static str {
        match self {
            Pick::Gpu => "gpu",
            Pick::Software => "software",
        }
    }
}

impl fmt::Display for Pick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What the process has: nothing registered, a renderer that isn't ready (and says why), or one
/// that is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Have {
    None,
    NotReady(String),
    Ready,
}

/// What a take needs of the renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Depth of field (`f_number`), not on the GPU yet (#3003).
    pub f_number: bool,
    /// Something else the GPU renderer doesn't draw yet, as a phrase.
    pub other: Option<&'static str>,
}

/// The decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Draw with this renderer. A software pick after `auto` fell back says why in `note`.
    Run { pick: Pick, note: Option<String>, registered: bool },
    /// `gpu` with no renderer here: the desktop's process may have one.
    HandOff,
}

/// The depth of field's note, and its refusal under `gpu`.
const F_NUMBER: &str = "depth of field (`f_number`) isn't drawn on the GPU yet (#3003)";

pub fn choose(request: Request, have: &Have, needs: Needs) -> Result<Choice, String> {
    let unmet = needs.f_number.then(|| F_NUMBER.to_owned()).or(needs.other.map(str::to_owned));
    let run = |pick, note: Option<String>, registered| Ok(Choice::Run { pick, note, registered });
    match request {
        Request::Software => run(Pick::Software, None, !matches!(have, Have::None)),
        Request::Gpu => match have {
            Have::None => Ok(Choice::HandOff),
            Have::NotReady(why) => Err(format!("the GPU renderer isn't ready: {why}")),
            Have::Ready => match unmet {
                Some(what) => Err(format!("`renderer` \"gpu\": {what}; use \"auto\" or \"software\"")),
                None => run(Pick::Gpu, None, true),
            },
        },
        Request::Auto => match have {
            Have::None => run(Pick::Software, Some("no GPU renderer in this process (the desktop window has one)".into()), false),
            Have::NotReady(why) => run(Pick::Software, Some(format!("the GPU renderer isn't ready: {why}")), true),
            Have::Ready => match unmet {
                Some(what) => run(Pick::Software, Some(format!("{what}; drawn in software")), true),
                None => run(Pick::Gpu, None, true),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picks(request: Request, have: &Have, f_number: bool) -> Result<Choice, String> {
        choose(request, have, Needs { f_number, other: None })
    }

    #[test]
    fn names_parse_and_unknown_ones_say_the_choices() {
        assert_eq!(Request::parse("auto"), Ok(Request::Auto));
        assert_eq!(Request::parse("gpu"), Ok(Request::Gpu));
        assert_eq!(Request::parse("software"), Ok(Request::Software));
        assert!(Request::parse("metal").expect_err("unknown").contains("auto, gpu or software"));
    }

    #[test]
    fn software_is_always_software() {
        for have in [Have::None, Have::Ready, Have::NotReady("x".into())] {
            let c = picks(Request::Software, &have, true).expect("software");
            assert!(matches!(c, Choice::Run { pick: Pick::Software, note: None, .. }), "{c:?}");
        }
    }

    #[test]
    fn gpu_runs_on_a_ready_renderer_or_is_refused_or_handed_off() {
        assert!(matches!(picks(Request::Gpu, &Have::Ready, false), Ok(Choice::Run { pick: Pick::Gpu, note: None, .. })));
        assert_eq!(picks(Request::Gpu, &Have::None, false), Ok(Choice::HandOff));
        let e = picks(Request::Gpu, &Have::NotReady("no adapter".into()), false).expect_err("not ready");
        assert!(e.contains("no adapter"), "{e}");
        let e = picks(Request::Gpu, &Have::Ready, true).expect_err("f_number");
        assert!(e.contains("f_number") && e.contains("#3003"), "{e}");
    }

    #[test]
    fn another_unmet_need_is_refused_under_gpu_and_falls_back_under_auto() {
        let needs = Needs { f_number: false, other: Some("`transparent` isn't drawn on the GPU") };
        assert!(choose(Request::Gpu, &Have::Ready, needs).expect_err("refused").contains("`transparent`"));
        match choose(Request::Auto, &Have::Ready, needs).expect("falls back") {
            Choice::Run { pick: Pick::Software, note: Some(n), .. } => assert!(n.contains("`transparent`"), "{n}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn auto_prefers_a_ready_renderer_and_says_why_it_fell_back() {
        assert!(matches!(picks(Request::Auto, &Have::Ready, false), Ok(Choice::Run { pick: Pick::Gpu, note: None, .. })));
        for (have, f_number, why) in [
            (Have::None, false, "no GPU renderer"),
            (Have::NotReady("device lost".into()), false, "device lost"),
            (Have::Ready, true, "f_number"),
        ] {
            match picks(Request::Auto, &have, f_number).expect("falls back") {
                Choice::Run { pick: Pick::Software, note: Some(n), .. } => assert!(n.contains(why), "{n}"),
                other => panic!("{other:?}"),
            }
        }
    }
}
