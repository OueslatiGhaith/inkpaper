use inkpaper_ui::prelude::*;

#[component]
struct Row {
    #[prop(optional)]
    selected: bool,
}

fn main() {
    let _ = Row::builder().build();
}
