//! One shell argv classifier: an interactive shell has no command or script,
//! so its first prompt arrives as terminal input, while a `-c` command or a
//! script operand executes from argv and must never receive stdin. Shared by
//! window admission (a bare shell would hold its window open) and spawn
//! delivery (a script's stdin is its own).

/// An interactive shell with no command or script: `zsh -f`, `bash -l`, `sh`.
pub(crate) fn is_bare_shell(command: &[String]) -> bool {
    let Some((program, args)) = command.split_first() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    if !matches!(name, "sh" | "bash" | "zsh" | "fish" | "dash") {
        return false;
    }
    // -s reads the script from stdin, so later operands are $1.., not a file;
    // fish documents no -s, so its operands keep the script rule.
    let supports_stdin_flag = matches!(name, "sh" | "bash" | "zsh" | "dash");
    let mut stdin_mode = false;
    // a shell is bounded only by a -c command or a script operand; options,
    // including those that take a value (-O extglob, -o pipefail), are not.
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                if stdin_mode {
                    return true;
                }
                return args.next().is_none();
            }
            "--rcfile" | "--init-file" | "--init-command" => {
                args.next();
            }
            "--command" => return false,
            flag if flag.starts_with("--") => {}
            flag if flag.starts_with('-') || flag.starts_with('+') => {
                if flag[1..].contains('c') {
                    return false;
                }
                if supports_stdin_flag && flag[1..].contains('s') {
                    stdin_mode = true;
                }
                // a cluster ending in o or O takes the next word as its value.
                if flag.ends_with(['o', 'O']) {
                    args.next();
                }
            }
            _ => {
                // in stdin mode the first operand is $1 and the rest are $2..,
                // so the shell still reads its script from stdin.
                if stdin_mode {
                    return true;
                }
                return false;
            }
        }
    }
    true
}
