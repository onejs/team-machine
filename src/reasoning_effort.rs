pub const LEVELS: [&str; 7] = [
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

pub fn canonical(value: &str) -> Option<&'static str> {
    LEVELS.iter().copied().find(|level| *level == value)
}

pub fn is_known(value: &str) -> bool {
    canonical(value).is_some()
}
