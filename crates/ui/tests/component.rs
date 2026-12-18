use inkpaper_ui::prelude::*;

type TestRuntime = Runtime;

#[component]
struct Greeting<'a> {
    title: &'a str,
    subtitle: &'a str,
}

impl RenderOnce for Greeting<'_> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        rsx! {
            <div class="flex flex-col">
                <text>{self.title}</text>
                <text>{self.subtitle}</text>
            </div>
        }
    }
}

#[component]
struct Divider;

impl RenderOnce for Divider {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        rsx! {
            <div class="w-full h-[1px] bg-black" />
        }
    }
}

#[component]
struct TaggedValue<'a, T>
where
    T: Copy,
{
    label: &'a str,
    value: T,
}

struct RootView;

impl Render for RootView {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        let greeting = Greeting::builder()
            .subtitle("World")
            .title("Hello")
            .build();
        let divider = Divider::builder().build();

        rsx! {
            <div>
                {greeting}
                {divider}
            </div>
        }
    }
}

#[test]
fn component_builder_sets_fields_in_any_order_and_mounts() {
    let mut runtime = TestRuntime::new(pool());

    runtime.create_root(|_| RootView).unwrap();
    runtime.rebuild().unwrap();

    assert_eq!(
        runtime.frame_text_bytes_used(),
        "Hello".len() + "World".len()
    );
    // root entity node + root div + greeting div + 2 text nodes + divider div
    assert_eq!(runtime.frame_node_count(), 6);
}

#[test]
fn component_builder_preserves_generics_and_where_clauses() {
    let tagged = TaggedValue::builder().label("Count").value(42_u32).build();

    assert_eq!(tagged.label, "Count");
    assert_eq!(tagged.value, 42);
}

/// a pool large enough for this file's runtimes, over leaked memory
fn pool() -> inkpaper_ui::Pool {
    inkpaper_ui::Pool::new(Box::leak(Box::<[u8]>::new_uninit_slice(256 * 1024)))
}
