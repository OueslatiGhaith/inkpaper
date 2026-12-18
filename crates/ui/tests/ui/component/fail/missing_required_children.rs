use inkpaper_ui::prelude::*;

#[component]
struct Modal<C> {
    #[children(required)]
    children: C,
}

impl<C: Children> RenderOnce for Modal<C> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        rsx! {
            <div>{self.children}</div>
        }
    }
}

fn main() {
    let _ = rsx! {
        <Modal />
    };
}
