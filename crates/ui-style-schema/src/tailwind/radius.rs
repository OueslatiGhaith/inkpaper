pub fn resolve_pixels(value: &str) -> Option<i32> {
    match value {
        "none" => Some(0),
        "xs" => Some(2),
        "sm" => Some(4),
        "md" => Some(6),
        "lg" => Some(8),
        "xl" => Some(12),
        "2xl" => Some(16),
        "3xl" => Some(24),
        "4xl" => Some(32),
        "full" => Some(i32::MAX),
        _ => None,
    }
}
