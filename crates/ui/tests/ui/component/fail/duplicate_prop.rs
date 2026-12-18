use inkpaper_ui::prelude::*;

#[component]
struct Row<'a> {
    label: &'a str,
    selected: bool,
}

fn main() {
    let _ = Row::builder()
        .label("First")
        .label("Second")
        .selected(true)
        .build();
}
