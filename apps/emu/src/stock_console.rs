//! The stock console commands simee doesn't carry out (#4608): their help and what stock answers when
//! the arguments are missing or wrong, or when there is nothing to undo. A call that would do
//! something on stock is a `KO` that says simee doesn't do it (but `proxy`'s, which the console
//! carries out itself, #3596). `testdata/console-37.2.13.txt` is
//! what stock answered.

/// A group's sub-commands and what each does.
type Subcommands = &'static [(&'static str, &'static str)];

/// Stock's command, its help, and its sub-commands if it has any.
const COMMANDS: &[(&str, &str, Subcommands)] = &[
    ("restart", "restart the emulator instance", &[]),
    ("grpc", "This allows you to start the grpc endpoint at the given port", &[]),
    ("qemu", "allows to connect to the QEMU virtual machine monitor\r\n", &[("monitor", "enter QEMU monitor")]),
    (
        "physics",
        "allows you to record and playback physical model state changes\r\n",
        &[("record-gt", "start recording ground truth of the physical model's 6dof poses"), ("stop", "stop recording ground truth")],
    ),
    (
        "multidisplay",
        "allows you to create/modify/delete displays besides the default android display, as an example,\r\n\
         'multidisplay add 1 1200 800 240 0' will create/modify display 1 with dimension 1200x800,\r\n \
         dpi 240 and the default flag\r\n\
         'multidisplay del 1' will delete the display 1\r\n",
        &[("add", "add new or modify existing display"), ("del", "remove existing display")],
    ),
    (
        "icebox",
        "allows emulator to automatically take snapshot on uncaught exceptions, for test and debug purpose. (experimental)",
        &[("track", "(experimental) track exceptions in <pid> and take (up to [max_snapshots]) snasphots when there are assert failures")],
    ),
    ("nodraw", "turn on/off NoDraw mode. (experimental)", &[]),
    (
        "resize-display",
        "Allows you to resize the default display resolution to the following preset sizes (for example)\r\n\
         \tindex: size type, width-height-dpi\r\n\
         \t0: phone size, 1080-2340-420\r\n\
         \t1: unfolded size, 1768-2208-420\r\n\
         \t2: tablet size, 1920-1200-240\r\n\
         As an example: 'resize-display 2' resizes the default display to the size of tablet",
        &[],
    ),
    (
        "virtualscene-image",
        "Usage: virtualscene-image <wall|table> [path-to-image].\r\nIf path-to-image is void, restore default image.",
        &[],
    ),
    (
        "proxy",
        "manage network proxy server settings\r\n",
        &[("set", "set the proxy server to use"), ("clear", "clear proxy server setting")],
    ),
    ("phonenumber", "Usage: phonenumber <gsm-formatted number>.", &[]),
];

/// `help <command>` for one of these commands.
pub fn help(name: &str) -> Option<String> {
    let (name, about, subcommands) = COMMANDS.iter().find(|(n, ..)| *n == name)?;
    if subcommands.is_empty() {
        return Some(format!("{about}\r\nOK"));
    }
    Some(listed(about, &format!("   {name} "), subcommands, "OK"))
}

fn listed(about: &str, before: &str, subcommands: Subcommands, end: &str) -> String {
    let lines: String = subcommands.iter().map(|(name, what)| format!("{before}{name:<15}  {what}\r\n")).collect();
    format!("{about}\r\navailable sub-commands:\r\n{lines}\r\n{end}")
}

/// The answer to one of these commands, or `None` when `words` names another.
pub fn answer(words: &[&str]) -> Option<String> {
    let (&cmd, args) = words.split_first()?;
    let (_, about, subcommands) = COMMANDS.iter().find(|(n, ..)| *n == cmd)?;
    if let Some(ko) = match args.first() {
        _ if subcommands.is_empty() => None,
        None => Some("KO: missing sub-command"),
        Some(sub) if !subcommands.iter().any(|(name, _)| name == sub) => Some("KO:  bad sub-command"),
        Some(_) => None,
    } {
        return Some(listed(about, "    ", subcommands, ko));
    }
    let undone = |why: &str| format!("KO: '{}' is not implemented in simee yet{why}", words.join(" "));
    Some(match (cmd, args) {
        ("grpc", [port]) if port.parse::<u16>().is_ok() => undone(": start emu with -grpc <port>"),
        ("grpc", _) => "KO: Usage: \"grpc <port>\"".into(),
        ("physics", ["stop", ..]) => "OK".into(),
        ("physics", [_]) => "KO: missing <file> argument".into(),
        ("physics", [_, file, ..]) if file.contains(['/', '\\']) || file.contains("..") => {
            "KO: <file> must be a bare filename (written under the AVD content directory); path separators and '..' are not allowed".into()
        }
        // The answers to words that are no numbers are simee's own: stock ends there.
        ("multidisplay", ["add", rest @ ..]) if rest.len() < 5 => "KO: not enough arguments".into(),
        ("multidisplay", ["add", id, ..]) if !id.parse().is_ok_and(|id: u32| (1..=8).contains(&id)) => {
            "KO: invalid display id; valid ids are from 1 to 8 inclusive".into()
        }
        ("multidisplay", ["del"]) => "KO: empty arguments".into(),
        // No display but the default one is ever there to delete.
        ("multidisplay", ["del", ..]) => "KO: invalid display id".into(),
        ("icebox", [_]) => "KO: pid required".into(),
        ("icebox", [_, pid, ..]) if pid.parse::<i32>().is_err() => format!("KO: Bad process ID {pid}"),
        ("nodraw", ["off"]) => "OK".into(),
        ("nodraw", ["on"]) => undone(""),
        ("nodraw", _) => "KO: expecting nodraw parameter: on/off.".into(),
        // What stock says where the display isn't resizable; simee has no resizable one.
        ("resize-display", [index]) => match index.parse::<i32>() {
            Ok(0..=2) => "KO: Failed to resize display".into(),
            Ok(index) => format!("KO: size index {index} not supported"),
            Err(_) => RESIZE_USAGE.into(),
        },
        ("resize-display", _) => RESIZE_USAGE.into(),
        ("virtualscene-image", ["wall" | "table", ..]) => undone(""),
        ("virtualscene-image", _) => "KO usage: \"virtualscene-image <wall|table> [path-to-image]\"".into(),
        ("proxy", ["clear", ..]) => "OK".into(),
        ("proxy", [_]) => "KO: Argument missing".into(),
        ("proxy", [_, server, ..]) if !names_a_port(server) => "KO: Failed to set proxy".into(),
        ("phonenumber", []) => "KO usage: \"phonenumber <gsm-formatted number>\"".into(),
        ("phonenumber", number) if !(number.len() == 1 && number[0].bytes().all(|b| b.is_ascii_digit())) => {
            format!("KO: Failed to set phone number: {}", number.join(" "))
        }
        _ => undone(""),
    })
}

const RESIZE_USAGE: &str = "KO usage: \"resize-display <index>\" 0: phone\t1: unfolded\t2: tablet";

/// Whether `server` ends in `:<port>`, as every proxy address does.
fn names_a_port(server: &str) -> bool {
    server.rsplit_once(':').is_some_and(|(host, port)| !host.is_empty() && port.trim_end_matches('/').parse::<u16>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stock's transcript: each command and its reply.
    fn transcript() -> Vec<(&'static str, String)> {
        let text = include_str!("../testdata/console-37.2.13.txt");
        let mut out: Vec<(&str, String)> = Vec::new();
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            match (line.strip_prefix("> "), out.last_mut()) {
                (Some(command), _) => out.push((command, String::new())),
                (None, Some((_, reply))) => {
                    reply.push_str(line);
                    reply.push('\n');
                }
                (None, None) => panic!("a reply with no command: {line}"),
            }
        }
        out
    }

    /// What stock does on these and simee doesn't.
    const UNDONE: &[&str] = &[
        "multidisplay add 1 1200 800 240 0",
        "multidisplay add 1 10 10 1 0",
        "icebox track 999999 1",
        "nodraw on",
        "virtualscene-image wall",
        "virtualscene-image table",
        "virtualscene-image wall /nonexistent/a.png",
        "proxy set 127.0.0.1:9",
        "proxy set http://127.0.0.1:9",
        "phonenumber 15551234567",
        "grpc 0",
        "restart x",
    ];

    #[test]
    fn each_command_answers_as_stock_did() {
        let stock = transcript();
        assert_eq!(stock.len(), 67);
        for (command, reply) in &stock {
            let words: Vec<&str> = command.split_whitespace().collect();
            let ours = match words[..] {
                ["help", name] => help(name),
                _ => answer(&words),
            };
            let ours = ours.unwrap_or_else(|| panic!("`{command}` isn't answered")).replace('\r', "");
            if UNDONE.contains(command) {
                assert!(ours.starts_with(&format!("KO: '{command}' is not implemented in simee yet")), "{command}: {ours}");
            } else {
                // Stock forgets the line break before this one OK.
                let reply = reply.replace("size of tabletOK", "size of tablet\nOK");
                assert_eq!(ours, reply.trim_end_matches('\n'), "{command}");
            }
        }
        for command in UNDONE {
            assert!(stock.iter().any(|(c, _)| c == command), "{command} isn't in the transcript");
        }
        for (name, ..) in COMMANDS {
            assert!(stock.iter().any(|(c, _)| c.split(' ').next() == Some(name)), "{name} isn't in the transcript");
        }
    }

    #[test]
    fn words_that_end_stock_are_refused() {
        assert_eq!(answer(&["multidisplay", "del", "x"]).as_deref(), Some("KO: invalid display id"));
        let add = answer(&["multidisplay", "add", "a", "b", "c", "d", "e"]).expect("answered");
        assert_eq!(add, "KO: invalid display id; valid ids are from 1 to 8 inclusive");
    }

    #[test]
    fn other_commands_are_someone_elses() {
        // Stock 37.2.13 has no `wifi`: it answers "unknown command".
        for other in ["wifi", "help", "geo", ""] {
            assert_eq!((answer(&[other]), help(other)), (None, None), "{other}");
        }
        assert_eq!(answer(&[]), None);
    }
}
