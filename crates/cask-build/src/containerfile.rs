//! Containerfile and Dockerfile parsing (whitepaper section 4.5, version 2).
//!
//! Supported instructions: FROM, RUN, COPY, ENV, CMD and ENTRYPOINT. RUN, CMD and
//! ENTRYPOINT take a shell form or an exec (JSON array) form. Comments, blank lines and
//! backslash line continuations are handled. Any other instruction is an error that names
//! it and gives its line number.

/// File names a build recipe may use, in the order they are looked for.
pub const RECIPE_FILE_NAMES: [&str; 2] = ["Containerfile", "Dockerfile"];

/// A command given either as a shell string or as an argument vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// Run through the shell, as `/bin/sh -c`.
    Shell(String),
    /// Run directly, with these arguments.
    Exec(Vec<String>),
}

/// One supported instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Instruction {
    /// The base image.
    From(String),
    /// A command run during the build.
    Run(Form),
    /// Copies files from the build context into the image.
    Copy {
        /// Sources, relative to the build context.
        sources: Vec<String>,
        /// Destination inside the image.
        dest: String,
    },
    /// Environment variables, in order.
    Env(Vec<(String, String)>),
    /// The default command.
    Cmd(Form),
    /// The entrypoint.
    Entrypoint(Form),
}

/// An instruction with the line it started on (1-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The line the instruction starts on.
    pub line: usize,
    /// The instruction.
    pub instruction: Instruction,
}

/// Errors from parsing a recipe.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// An instruction this version does not support.
    #[error("line {line}: unsupported instruction {name}")]
    Unsupported {
        /// The line number.
        line: usize,
        /// The instruction name, as written.
        name: String,
    },
    /// An instruction with missing or malformed arguments.
    #[error("line {line}: {message}")]
    Malformed {
        /// The line number.
        line: usize,
        /// What is wrong.
        message: String,
    },
}

/// Joins backslash-continued lines, and drops comments and blank lines. Each result keeps
/// the line number it started on.
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut pending: Option<(usize, String)> = None;
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some((start, mut acc)) = pending.take() {
            if trimmed.is_empty() {
                // A blank line inside a continuation ends it.
                out.push((start, acc));
                continue;
            }
            if let Some(cont) = trimmed.strip_suffix('\\') {
                acc.push(' ');
                acc.push_str(cont.trim_end());
                pending = Some((start, acc));
            } else {
                acc.push(' ');
                acc.push_str(trimmed);
                out.push((start, acc));
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(cont) = trimmed.strip_suffix('\\') {
            pending = Some((line_no, cont.trim_end().to_owned()));
        } else {
            out.push((line_no, trimmed.to_owned()));
        }
    }
    if let Some(p) = pending {
        out.push(p);
    }
    out
}

fn form_of(args: &str) -> Form {
    let t = args.trim();
    if t.starts_with('[') {
        if let Ok(list) = serde_json::from_str::<Vec<String>>(t) {
            return Form::Exec(list);
        }
    }
    Form::Shell(t.to_owned())
}

/// Parses a recipe into its steps, in order.
pub fn parse(text: &str) -> Result<Vec<Step>, ParseError> {
    let mut steps = Vec::new();
    for (line, logical) in logical_lines(text) {
        let (name, args) = match logical.split_once(char::is_whitespace) {
            Some((n, a)) => (n, a.trim()),
            None => (logical.as_str(), ""),
        };
        let malformed = |message: &str| ParseError::Malformed {
            line,
            message: message.to_owned(),
        };
        let instruction = match name.to_ascii_uppercase().as_str() {
            "FROM" => {
                let image = args
                    .split_whitespace()
                    .next()
                    .ok_or_else(|| malformed("FROM needs an image"))?;
                Instruction::From(image.to_owned())
            }
            "RUN" => {
                if args.is_empty() {
                    return Err(malformed("RUN needs a command"));
                }
                Instruction::Run(form_of(args))
            }
            "CMD" => {
                if args.is_empty() {
                    return Err(malformed("CMD needs a command"));
                }
                Instruction::Cmd(form_of(args))
            }
            "ENTRYPOINT" => {
                if args.is_empty() {
                    return Err(malformed("ENTRYPOINT needs a command"));
                }
                Instruction::Entrypoint(form_of(args))
            }
            "COPY" => {
                let mut parts: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
                if parts.len() < 2 {
                    return Err(malformed(
                        "COPY needs at least one source and a destination",
                    ));
                }
                let dest = parts.pop().unwrap_or_default();
                Instruction::Copy {
                    sources: parts,
                    dest,
                }
            }
            "ENV" => Instruction::Env(parse_env(args).map_err(|m| malformed(&m))?),
            other => {
                return Err(ParseError::Unsupported {
                    line,
                    name: other.to_owned(),
                });
            }
        };
        steps.push(Step { line, instruction });
    }
    Ok(steps)
}

/// Parses `ENV key value` or `ENV key=value [key=value ...]`.
fn parse_env(args: &str) -> Result<Vec<(String, String)>, String> {
    if args.is_empty() {
        return Err("ENV needs a key and a value".into());
    }
    if args.contains('=') {
        let mut out = Vec::new();
        for pair in args.split_whitespace() {
            let (k, v) = pair
                .split_once('=')
                .ok_or_else(|| format!("ENV {pair:?} needs key=value"))?;
            out.push((k.to_owned(), v.to_owned()));
        }
        return Ok(out);
    }
    let (k, v) = args
        .split_once(char::is_whitespace)
        .ok_or_else(|| "ENV needs a key and a value".to_string())?;
    Ok(vec![(k.to_owned(), v.trim().to_owned())])
}

impl std::fmt::Display for Form {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Form::Shell(cmd) => write!(f, "{cmd}"),
            Form::Exec(args) => write!(f, "{args:?}"),
        }
    }
}

/// The instruction as it reads in a Containerfile, for progress and error messages.
impl std::fmt::Display for Instruction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Instruction::From(base) => write!(f, "FROM {base}"),
            Instruction::Run(form) => write!(f, "RUN {form}"),
            Instruction::Copy { sources, dest } => write!(f, "COPY {} {dest}", sources.join(" ")),
            Instruction::Env(pairs) => {
                let pairs: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
                write!(f, "ENV {}", pairs.join(" "))
            }
            Instruction::Cmd(form) => write!(f, "CMD {form}"),
            Instruction::Entrypoint(form) => write!(f, "ENTRYPOINT {form}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_six_instructions_in_both_forms() {
        let text = "\
# a comment
FROM alpine:3.20
RUN echo hello
RUN [\"sh\", \"-c\", \"echo exec\"]
COPY app/ /srv/app
ENV GREETING hello
ENV A=1 B=2
CMD [\"/bin/app\"]
ENTRYPOINT /bin/entry
";
        let steps = parse(text).unwrap();
        let kinds: Vec<&Instruction> = steps.iter().map(|s| &s.instruction).collect();
        assert_eq!(kinds[0], &Instruction::From("alpine:3.20".into()));
        assert_eq!(
            kinds[1],
            &Instruction::Run(Form::Shell("echo hello".into()))
        );
        assert_eq!(
            kinds[2],
            &Instruction::Run(Form::Exec(vec![
                "sh".into(),
                "-c".into(),
                "echo exec".into()
            ]))
        );
        assert_eq!(
            kinds[3],
            &Instruction::Copy {
                sources: vec!["app/".into()],
                dest: "/srv/app".into()
            }
        );
        assert_eq!(
            kinds[4],
            &Instruction::Env(vec![("GREETING".into(), "hello".into())])
        );
        assert_eq!(
            kinds[5],
            &Instruction::Env(vec![("A".into(), "1".into()), ("B".into(), "2".into())])
        );
        assert_eq!(
            kinds[6],
            &Instruction::Cmd(Form::Exec(vec!["/bin/app".into()]))
        );
        assert_eq!(
            kinds[7],
            &Instruction::Entrypoint(Form::Shell("/bin/entry".into()))
        );
        assert_eq!(
            steps[0].line, 2,
            "the comment line is skipped and line numbers count it"
        );
    }

    #[test]
    fn continuation_lines_are_joined_and_keep_their_start_line() {
        let text = "FROM base\nRUN apt-get update && \\\n    apt-get install -y curl\n";
        let steps = parse(text).unwrap();
        assert_eq!(steps[1].line, 2);
        assert_eq!(
            steps[1].instruction,
            Instruction::Run(Form::Shell(
                "apt-get update && apt-get install -y curl".into()
            ))
        );
    }

    #[test]
    fn unsupported_instruction_names_it_and_its_line() {
        let err = parse("FROM base\n\nHEALTHCHECK CMD true\n").unwrap_err();
        assert_eq!(
            err,
            ParseError::Unsupported {
                line: 3,
                name: "HEALTHCHECK".into()
            }
        );
        assert_eq!(
            err.to_string(),
            "line 3: unsupported instruction HEALTHCHECK"
        );
    }

    #[test]
    fn malformed_instructions_are_errors_with_a_line() {
        assert!(matches!(
            parse("FROM\n"),
            Err(ParseError::Malformed { line: 1, .. })
        ));
        assert!(matches!(
            parse("COPY onlyone\n"),
            Err(ParseError::Malformed { line: 1, .. })
        ));
        assert!(matches!(
            parse("ENV lonely\n"),
            Err(ParseError::Malformed { line: 1, .. })
        ));
    }

    #[test]
    fn both_recipe_file_names_are_known() {
        assert_eq!(RECIPE_FILE_NAMES, ["Containerfile", "Dockerfile"]);
    }
}
