use inkpaper_ui::prelude::*;

struct NotAComponent;

fn main() {
    let _ = rsx! {
        <NotAComponent />
    };
}
