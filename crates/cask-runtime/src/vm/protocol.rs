//! The control protocol between the VM backend and the VM monitor (V1.5-5).
//!
//! The monitor listens on a Unix socket in the container directory. The backend connects, sends
//! one request line, and reads one reply line. A restarted backend reattaches by connecting to the
//! same socket, so state is always read from the monitor that owns the VM.
//!
//! Requests: `state`, `start`, `kill N`, `delete`.
//! Replies: `ok`, `error TEXT`, or `state JSON`, where JSON is one `Record` with no newlines.

/// A request from the backend to the monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Report the container's state.
    State,
    /// Release the entrypoint.
    Start,
    /// Send a signal to the entrypoint.
    Kill(i32),
    /// Stop the VM and exit.
    Delete,
}

/// A reply from the monitor to the backend. `State` carries the record as JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// The request succeeded.
    Ok,
    /// The request failed, with the reason.
    Error(String),
    /// The container's state, as one line of JSON.
    State(String),
}

/// The request line for a request, with its newline.
pub fn encode_request(request: Request) -> String {
    match request {
        Request::State => "state\n".to_owned(),
        Request::Start => "start\n".to_owned(),
        Request::Kill(signal) => format!("kill {signal}\n"),
        Request::Delete => "delete\n".to_owned(),
    }
}

/// Parses one request line, without its newline.
pub fn parse_request(line: &str) -> Result<Request, String> {
    match line {
        "state" => Ok(Request::State),
        "start" => Ok(Request::Start),
        "delete" => Ok(Request::Delete),
        _ => match line.strip_prefix("kill ") {
            Some(number) => number
                .parse::<i32>()
                .ok()
                .filter(|n| *n > 0)
                .map(Request::Kill)
                .ok_or_else(|| format!("bad signal in {line:?}")),
            None => Err(format!("unknown request {line:?}")),
        },
    }
}

/// The reply line for a reply, with its newline.
pub fn encode_reply(reply: &Reply) -> String {
    match reply {
        Reply::Ok => "ok\n".to_owned(),
        Reply::Error(text) => format!("error {}\n", text.replace('\n', " ")),
        Reply::State(json) => format!("state {json}\n"),
    }
}

/// Parses one reply line, without its newline.
pub fn parse_reply(line: &str) -> Result<Reply, String> {
    if line == "ok" {
        return Ok(Reply::Ok);
    }
    if let Some(text) = line.strip_prefix("error ") {
        return Ok(Reply::Error(text.to_owned()));
    }
    if let Some(json) = line.strip_prefix("state ") {
        return Ok(Reply::State(json.to_owned()));
    }
    Err(format!("unknown reply {line:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        for request in [
            Request::State,
            Request::Start,
            Request::Kill(15),
            Request::Delete,
        ] {
            let line = encode_request(request);
            assert!(line.ends_with('\n'));
            assert_eq!(parse_request(line.trim_end()), Ok(request));
        }
    }

    #[test]
    fn bad_requests_are_refused() {
        assert!(parse_request("").is_err());
        assert!(parse_request("reboot").is_err());
        assert!(parse_request("kill").is_err());
        assert!(parse_request("kill x").is_err());
        assert!(parse_request("kill 0").is_err());
        assert!(parse_request("kill -9").is_err());
    }

    #[test]
    fn replies_round_trip() {
        for reply in [
            Reply::Ok,
            Reply::Error("container is not running".into()),
            Reply::State("{\"status\":\"running\"}".into()),
        ] {
            let line = encode_reply(&reply);
            assert_eq!(parse_reply(line.trim_end()), Ok(reply));
        }
    }

    #[test]
    fn an_error_reply_stays_on_one_line() {
        assert_eq!(encode_reply(&Reply::Error("a\nb".into())), "error a b\n");
    }

    #[test]
    fn unknown_replies_are_refused() {
        assert!(parse_reply("maybe").is_err());
    }
}
