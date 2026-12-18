use inkpaper_ui::prelude::*;

#[component]
struct Leaf;

impl RenderOnce for Leaf {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        rsx! { <div /> }
    }
}

fn main() {
    let _ = rsx! {
        <Leaf>
            <text>"Nope"</text>
        </Leaf>
    };
}
