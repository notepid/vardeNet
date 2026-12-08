//! The VARA-style command lines, in both roles: what the local program sends to
//! us, and what the modem sends to us.

/// Trimmed and upper case: the one spelling of a call sign or net name.
pub fn norm(s: &str) -> String {
    s.trim().to_ascii_uppercase()
}

/// Call sign as VardeFM accepts it: 3-7 characters A-Z/0-9, optional SSID -1..-15, -T or -R.
pub fn valid_call(c: &str) -> bool {
    let c = c.to_ascii_uppercase();
    let (base, ssid) = match c.split_once('-') {
        Some((b, s)) => (b, Some(s)),
        None => (c.as_str(), None),
    };
    let base_ok = (3..=7).contains(&base.len()) && base.chars().all(|ch| ch.is_ascii_alphanumeric());
    let ssid_ok = match ssid {
        None => true,
        Some("T" | "R") => true,
        // Digits only: `parse` alone would take "+5".
        Some(s) => {
            s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<u8>().is_ok_and(|n| (1..=15).contains(&n))
                && !s.starts_with('0')
        }
    };
    base_ok && ssid_ok
}

/// Net name: 3-9 characters A-Z/0-9/`_`/`-`. One that also passes [`valid_call`]
/// can be typed into any program's VIA field.
pub fn valid_net_name(n: &str) -> bool {
    (3..=9).contains(&n.len()) && n.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// A command from the local program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgCmd {
    MyCall(Vec<String>),
    Listen(bool),
    Connect {
        source: String,
        target: String,
        /// A net name, or digipeaters for a direct call.
        via: Vec<String>,
    },
    Disconnect,
    Abort,
    Version,
    /// Accepted for compatibility, no effect.
    Ignored,
}

/// The program may register this many call signs; the modem takes five and the
/// node's own call sign needs one of them.
pub const MAX_PROG_CALLS: usize = 4;

/// Parse one command line from the program. `Err` means we answer `WRONG`.
#[allow(clippy::result_unit_err)]
pub fn parse_prog(line: &str) -> Result<ProgCmd, ()> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some(first) = words.first() else { return Err(()) };
    let kw = first.to_ascii_uppercase();
    let args = &words[1..];
    let arg = |i: usize| args.get(i).map(|s| s.to_ascii_uppercase());
    let on_off = |a: Option<String>| match a.as_deref() {
        Some("ON") => Ok(true),
        Some("OFF") => Ok(false),
        _ => Err(()),
    };
    match kw.as_str() {
        "MYCALL" => {
            if args.is_empty() || args.len() > MAX_PROG_CALLS || !args.iter().all(|c| valid_call(c)) {
                return Err(());
            }
            Ok(ProgCmd::MyCall(args.iter().map(|c| norm(c)).collect()))
        }
        "LISTEN" if args.len() == 1 => on_off(arg(0)).map(ProgCmd::Listen),
        "CONNECT" => {
            let via = match args.get(2) {
                None if args.len() == 2 => &args[2..],
                Some(v) if v.eq_ignore_ascii_case("VIA") && (4..=5).contains(&args.len()) => &args[3..],
                _ => return Err(()),
            };
            if !args[..2].iter().all(|c| valid_call(c)) || !via.iter().all(|c| valid_call(c) || valid_net_name(c)) {
                return Err(());
            }
            Ok(ProgCmd::Connect {
                source: norm(args[0]),
                target: norm(args[1]),
                via: via.iter().map(|c| norm(c)).collect(),
            })
        }
        "DISCONNECT" if args.is_empty() => Ok(ProgCmd::Disconnect),
        "ABORT" if args.is_empty() => Ok(ProgCmd::Abort),
        "VERSION" if args.is_empty() => Ok(ProgCmd::Version),
        "PUBLIC" | "CHAT" | "CWID" if args.len() == 1 => on_off(arg(0)).map(|_| ProgCmd::Ignored),
        "COMPRESSION" if matches!(arg(0).as_deref(), Some("OFF" | "TEXT" | "FILES")) && args.len() == 1 => {
            Ok(ProgCmd::Ignored)
        }
        "WINLINK" | "P2P" if arg(0).as_deref() == Some("SESSION") && args.len() == 1 => Ok(ProgCmd::Ignored),
        "BW500" | "BW2300" | "BW2750" if args.is_empty() => Ok(ProgCmd::Ignored),
        _ => Err(()),
    }
}

/// A line from the modem, as far as we look into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModemMsg {
    Ok,
    Wrong,
    Connected {
        source: String,
        destination: String,
        /// `NARROW` or `WIDE`.
        mode: String,
    },
    Disconnected,
    Pending,
    CancelPending,
    Buffer(usize),
    /// PTT, BUSY, IAMALIVE and anything newer: passed to the program as it is.
    Other,
}

pub fn parse_modem(line: &str) -> ModemMsg {
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        ["OK"] => ModemMsg::Ok,
        ["WRONG"] => ModemMsg::Wrong,
        ["DISCONNECTED"] => ModemMsg::Disconnected,
        ["PENDING"] => ModemMsg::Pending,
        ["CANCELPENDING"] => ModemMsg::CancelPending,
        ["BUFFER", n] => n.parse().map_or(ModemMsg::Other, ModemMsg::Buffer),
        ["CONNECTED", source, destination, rest @ ..] => ModemMsg::Connected {
            source: norm(source),
            destination: norm(destination),
            mode: rest.first().map_or_else(|| "NARROW".to_string(), |m| norm(m)),
        },
        _ => ModemMsg::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_signs() {
        for ok in ["LA2T", "la2t-7", "LA1AAA-15", "LA2TNET", "N0C", "LA2T-T", "LA2T-R"] {
            assert!(valid_call(ok), "{ok}");
        }
        for bad in ["LA", "LA2T-0", "LA2T-16", "LA2T-07", "LA2T-+5", "LA2T/P", "LA2T_NET", "LA2TNETT", "LA2T-", ""] {
            assert!(!valid_call(bad), "{bad}");
        }
    }

    #[test]
    fn net_names() {
        assert!(valid_net_name("LA2TNET"));
        assert!(valid_net_name("LA2T_NET"));
        assert!(!valid_net_name("AB"));
        assert!(!valid_net_name("LA2T NET"));
        assert!(!valid_net_name("TOOLONGNAME"));
    }

    #[test]
    fn program_commands() {
        assert_eq!(
            parse_prog("mycall la1aaa la1aaa-10"),
            Ok(ProgCmd::MyCall(vec!["LA1AAA".into(), "LA1AAA-10".into()]))
        );
        assert_eq!(parse_prog("MYCALL A1A B1B C1C D1D E1E"), Err(()), "the node call needs the fifth slot");
        assert_eq!(parse_prog("LISTEN ON"), Ok(ProgCmd::Listen(true)));
        assert_eq!(
            parse_prog("CONNECT LA1AAA LA2T-10"),
            Ok(ProgCmd::Connect { source: "LA1AAA".into(), target: "LA2T-10".into(), via: vec![] })
        );
        assert_eq!(
            parse_prog("connect la1aaa la2t-10 via la2t_net"),
            Ok(ProgCmd::Connect { source: "LA1AAA".into(), target: "LA2T-10".into(), via: vec!["LA2T_NET".into()] })
        );
        assert_eq!(
            parse_prog("CONNECT LA1AAA LA2T-10 VIA LA3DDD LA4EEE"),
            Ok(ProgCmd::Connect {
                source: "LA1AAA".into(),
                target: "LA2T-10".into(),
                via: vec!["LA3DDD".into(), "LA4EEE".into()]
            })
        );
        assert_eq!(parse_prog("CONNECT LA1AAA"), Err(()));
        assert_eq!(parse_prog("CONNECT LA1AAA LA2T-10 VIA"), Err(()));
        assert_eq!(parse_prog("CONNECT LA1AAA LA2T-10 VIA A1A B1B C1C"), Err(()));
        assert_eq!(parse_prog("CONNECT LA1AAA LA2T-10 LA3DDD"), Err(()));
        assert_eq!(parse_prog("DISCONNECT"), Ok(ProgCmd::Disconnect));
        assert_eq!(parse_prog("ABORT"), Ok(ProgCmd::Abort));
        assert_eq!(parse_prog("VERSION"), Ok(ProgCmd::Version));
        for ignored in ["PUBLIC ON", "CWID OFF", "COMPRESSION TEXT", "WINLINK SESSION", "P2P SESSION", "BW2300"] {
            assert_eq!(parse_prog(ignored), Ok(ProgCmd::Ignored), "{ignored}");
        }
        for wrong in ["", "HELLO", "LISTEN", "LISTEN MAYBE", "DISCONNECT NOW"] {
            assert_eq!(parse_prog(wrong), Err(()), "{wrong}");
        }
    }

    #[test]
    fn modem_lines() {
        assert_eq!(parse_modem("OK"), ModemMsg::Ok);
        assert_eq!(parse_modem("WRONG"), ModemMsg::Wrong);
        assert_eq!(parse_modem("BUFFER 1234"), ModemMsg::Buffer(1234));
        assert_eq!(
            parse_modem("CONNECTED LA1AAA-7 la2t-7 WIDE"),
            ModemMsg::Connected { source: "LA1AAA-7".into(), destination: "LA2T-7".into(), mode: "WIDE".into() }
        );
        assert_eq!(parse_modem("DISCONNECTED"), ModemMsg::Disconnected);
        assert_eq!(parse_modem("PENDING"), ModemMsg::Pending);
        for other in ["PTT ON", "BUSY OFF", "IAMALIVE", "VERSION VardeFM 0.3.3", "BUFFER x"] {
            assert_eq!(parse_modem(other), ModemMsg::Other, "{other}");
        }
    }
}
