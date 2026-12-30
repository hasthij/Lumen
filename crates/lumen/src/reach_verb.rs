//! What `lumen-reach` can be asked to do with a window. Shared by Lumen and the helper.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Minimize,
    Maximize,
    /// Back to how it was, taking the focus.
    Restore,
    /// Back on screen without the focus.
    Show,
    Close,
}

impl Verb {
    const ALL: [Self; 5] = [Self::Minimize, Self::Maximize, Self::Restore, Self::Show, Self::Close];

    pub fn name(self) -> &'static str {
        match self {
            Self::Minimize => "minimize",
            Self::Maximize => "maximize",
            Self::Restore => "restore",
            Self::Show => "show",
            Self::Close => "close",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.name() == name)
    }
}

/// The helper's arguments, `<verb> <window>`; None for anything else.
// Only the helper reads them; it is tested here because its UI access stops its own tests running.
#[cfg_attr(not(test), allow(dead_code))]
pub fn request(args: &[String]) -> Option<(Verb, isize)> {
    match args {
        [verb, window] => Some((Verb::parse(verb)?, window.parse().ok().filter(|&w| w != 0)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn takes_one_known_verb_and_a_window() {
        assert_eq!(request(&args(&["minimize", "42"])), Some((Verb::Minimize, 42)));
        assert_eq!(request(&args(&["close", "7"])), Some((Verb::Close, 7)));
    }

    #[test]
    fn refuses_anything_else() {
        for bad in [&[][..], &["close"], &["kill", "42"], &["close", "0"], &["close", "x"], &["close", "1", "2"]] {
            assert_eq!(request(&args(bad)), None, "{bad:?}");
        }
    }
}
