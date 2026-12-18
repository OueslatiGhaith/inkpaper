use core::sync::atomic::{AtomicUsize, Ordering};

use inkpaper_ui::{TextContent, prelude::*};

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
        let greeting = Greeting::builder().subtitle("World").title("Hello").build();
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

#[component]
struct ConfigurableRow<'a> {
    #[prop(into)]
    label: TextContent<'a>,
    #[prop(default)]
    selected: bool,
    #[prop(default = 2)]
    depth: u8,
    #[prop(default = "Default", into)]
    badge: TextContent<'a>,
    #[prop(optional)]
    hint: Option<&'a str>,
}

impl RenderOnce for ConfigurableRow<'_> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        let hint = self.hint.map(|value| rsx! { <text>{value}</text> });

        rsx! {
            <div>
                <text>{self.label}</text>
                <text>{self.badge}</text>
                {hint}
            </div>
        }
    }
}

#[test]
fn prop_defaults_into_and_optional_work_via_builder_and_rsx() {
    let defaults = ConfigurableRow::builder().label("WiFi").build();
    assert_eq!(defaults.label.as_str(), "WiFi");
    assert!(!defaults.selected);
    assert_eq!(defaults.depth, 2);
    assert_eq!(defaults.badge.as_str(), "Default");
    assert_eq!(defaults.hint, None);

    let bare_optional = ConfigurableRow::builder()
        .label(TextContent::Borrowed("Clock"))
        .selected(true)
        .depth(4)
        .badge("Custom")
        .hint("UTC+1")
        .build();
    assert_eq!(bare_optional.label.as_str(), "Clock");
    assert!(bare_optional.selected);
    assert_eq!(bare_optional.depth, 4);
    assert_eq!(bare_optional.badge.as_str(), "Custom");
    assert_eq!(bare_optional.hint, Some("UTC+1"));

    let existing_none: Option<&str> = None;
    let existing_some: Option<&str> = Some("Saved");
    let forwarded_none = ConfigurableRow::builder()
        .label("A")
        .hint(existing_none)
        .build();
    let forwarded_some = ConfigurableRow::builder()
        .label("B")
        .hint(existing_some)
        .build();
    assert_eq!(forwarded_none.hint, None);
    assert_eq!(forwarded_some.hint, Some("Saved"));

    let tree = rsx! {
        <div>
            <ConfigurableRow label="Minimal" />
            <ConfigurableRow label="With hint" hint="Tap" selected={true} />
            <ConfigurableRow label="Forwarded" hint={existing_some} />
        </div>
    };
    let _ = tree;
}

static DEFAULT_EVALS: AtomicUsize = AtomicUsize::new(0);

fn compute_default_size() -> Pixels {
    DEFAULT_EVALS.fetch_add(1, Ordering::Relaxed);
    px(24)
}

#[component]
struct LazyDefault {
    #[prop(default = compute_default_size())]
    size: Pixels,
}

#[test]
fn prop_default_expression_is_evaluated_lazily() {
    DEFAULT_EVALS.store(0, Ordering::Relaxed);

    let explicit = LazyDefault::builder().size(px(32)).build();
    assert_eq!(explicit.size, px(32));
    assert_eq!(DEFAULT_EVALS.load(Ordering::Relaxed), 0);

    let defaulted = LazyDefault::builder().build();
    assert_eq!(defaulted.size, px(24));
    assert_eq!(DEFAULT_EVALS.load(Ordering::Relaxed), 1);
}

#[component]
struct Card<'a, C: Children = NoChildren> {
    title: &'a str,
    #[prop(default)]
    bordered: bool,
    #[children]
    children: C,
}

impl<C: Children> RenderOnce for Card<'_, C> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        let _ = self.bordered;
        rsx! {
            <div class="p-4">
                <text>{self.title}</text>
                {self.children}
            </div>
        }
    }
}

#[component]
struct Modal<C>
where
    C: Children,
{
    #[children(required)]
    body: C,
}

impl<C: Children> RenderOnce for Modal<C> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        rsx! {
            <div class="p-4">
                {self.body}
            </div>
        }
    }
}

struct ChildrenHost {
    with_body: bool,
}

impl Render for ChildrenHost {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        let with_body = self.with_body;

        rsx! {
            <Modal>
                {#if with_body}
                    <Card title="Notes" bordered>
                        <text>"Line 1"</text>
                        <text>"Line 2"</text>
                    </Card>
                {:else}
                    <Card title="Notes" />
                {/if}
            </Modal>
        }
    }
}

#[test]
fn component_children_and_required_children_mount_in_rsx_and_builder() {
    let render = |with_body| {
        let mut runtime = TestRuntime::new(pool());
        runtime
            .create_root(move |_| ChildrenHost { with_body })
            .unwrap();
        runtime.rebuild().unwrap();

        (runtime.frame_node_count(), runtime.frame_text_bytes_used())
    };

    let (empty_nodes, empty_text) = render(false);
    let (body_nodes, body_text) = render(true);

    assert_eq!(empty_text, "Notes".len());
    assert_eq!(body_nodes, empty_nodes + 2);
    assert_eq!(body_text, empty_text + "Line 1".len() + "Line 2".len());

    // plain Rust builder setter also accepts any `Children`
    let card = Card::builder()
        .title("Builder")
        .children(text("Child"))
        .build();
    let _ = card;
}

#[component]
fn Hairline() -> impl IntoElement {
    rsx! {
        <div class="w-full h-[1px] bg-black" />
    }
}

#[component]
fn FnBadge(
    title: &str,
    #[prop(into)] subtitle: TextContent<'_>,
    #[prop(default)] active: bool,
    #[prop(optional)] hint: Option<&str>,
) -> impl IntoElement {
    let _ = active;
    let hint = hint.map(|value| rsx! { <text>{value}</text> });

    rsx! {
        <div>
            <text>{title}</text>
            <text>{subtitle}</text>
            {hint}
        </div>
    }
}

#[component]
fn FnShell(#[children] children: impl Children) -> impl IntoElement {
    rsx! {
        <div class="p-2">
            {children}
        </div>
    }
}

struct TestLabel(&'static str);

impl Global for TestLabel {}

#[component]
fn FnWithCx(#[cx] cx: &AppContext<'_>) -> impl IntoElement {
    let label = cx.try_global::<TestLabel>().map(|g| g.0).unwrap_or("None");

    rsx! {
        <text>{label}</text>
    }
}

struct FnComponentHost;

impl Render for FnComponentHost {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        let local_subtitle = String::from("Sub");

        rsx! {
            <FnShell>
                <FnBadge title="Main" subtitle={local_subtitle.as_str()} active hint="Tap" />
                <Hairline />
                <FnWithCx />
                <FnShell />
            </FnShell>
        }
    }
}

#[test]
fn fn_components_work_with_lifetimes_props_children_and_cx() {
    let mut runtime = TestRuntime::new(pool());
    runtime.set_global(TestLabel("Global")).unwrap();
    runtime.create_root(|_| FnComponentHost).unwrap();
    runtime.rebuild().unwrap();

    assert_eq!(
        runtime.frame_text_bytes_used(),
        "Main".len() + "Sub".len() + "Tap".len() + "Global".len()
    );
}

/// a pool large enough for this file's runtimes, over leaked memory
fn pool() -> inkpaper_ui::Pool {
    inkpaper_ui::Pool::new(Box::leak(Box::<[u8]>::new_uninit_slice(256 * 1024)))
}
