/// strip terminal control sequences while preserving text across chunk boundaries.
#[derive(Default)]
pub(crate) struct Stripper {
    state: StripState,
}

#[derive(Default)]
enum StripState {
    #[default]
    Text,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

impl Stripper {
    pub(crate) fn push(&mut self, input: &str) -> String {
        let mut output = String::with_capacity(input.len());
        for character in input.chars() {
            self.state = match self.state {
                StripState::Text if character == '\x1b' => StripState::Escape,
                StripState::Text => {
                    if character != '\r' {
                        output.push(character);
                    }
                    StripState::Text
                }
                StripState::Escape => match character {
                    '[' => StripState::Csi,
                    ']' => StripState::Osc,
                    _ => StripState::Text,
                },
                StripState::Csi if ('@'..='~').contains(&character) => StripState::Text,
                StripState::Csi => StripState::Csi,
                StripState::Osc if character == '\x07' => StripState::Text,
                StripState::Osc if character == '\x1b' => StripState::OscEscape,
                StripState::Osc => StripState::Osc,
                StripState::OscEscape if character == '\\' => StripState::Text,
                StripState::OscEscape => StripState::Osc,
            };
        }
        output
    }
}

/// strip ANSI controls from a complete text value.
pub fn strip(input: &str) -> String {
    Stripper::default().push(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_strip_removes_control_sequences() {
        {
            assert_eq!(strip("\x1b[31mred\x1b[0m"), "red");
        }

        {
            assert_eq!(strip("\x1b]0;title\x07rest"), "rest");
        }
    }
}
