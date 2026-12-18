#![deny(unused_braces)]

use inkpaper_ui::prelude::*;

fn assert_into_element(element: impl IntoElement) {
    let _ = element;
}

#[test]
fn rsx_builds_nested_divs() {
    let tree = rsx! {
        <div class="flex flex-col gap-2 p-3">
            <div class="w-full h-6"/>
            <div class="flex-1"/>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_accepts_complex_expression_children() {
    let enabled = true;

    let tree = rsx! {
        <div class="w-full">
            {
                div()
                    .p(px(8))
                    .when(enabled, |element| element.flex())
            }
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_tailwind_spacing() {
    let tree = rsx! {
        <div class="flex flex-col items-center justify-between w-full min-w-10 max-w-300 p-4 px-3 gap-2 top-1 rounded-lg border-2 "/>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_arbitrary_pixel_values() {
    let tree = rsx! {
        <div class="w-[240px] h-[160px] p-[10px] gap-1.5 rounded-[7px] border-[3px]" />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_rust_values_inside_classes() {
    let padding = px(10);
    let width = px(240);
    let background = Color::rgb(240, 240, 240);

    let tree = rsx! {
        <div class="w-{width} p-{padding} bg-{background}" />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_rust_values_may_contain_whitespace() {
    let tree = rsx! {
        <div class="
            p-{if true { px(10) } else { px(20) }}
            bg-{Color::rgb(240, 240, 240)}
        "/>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_tailwind_typography_defaults() {
    let tree = rsx! {
        <div class="text-lg leading-6 text-center wrap">
            {text("Hello")}
            <div class="wrap-anywhere">{text("0123456789abcdef")}</div>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_tailwind_utility_aliases() {
    let tree = rsx! {
        <div class="basis-4 basis-auto grow-2 shrink-1 "/>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_tailwind_neutral_colors() {
    let tree = rsx! {
        <div class="bg-zinc-100">
            <div class="bg-slate-500"/>
            <div class="bg-neutral-900"/>
            <div class="bg-mauve-500"/>
            <div class="bg-olive-500"/>
            <div class="bg-mist-500"/>
            <div class="bg-taupe-500"/>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_arbitrary_hex_colors() {
    let tree = rsx! {
        <div class="bg-[#f03] border-2 border-[#1a2b3c] text-[#abcdef]">
            {text("Hello")}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_distinguishes_overloaded_tailwind_namespaces() {
    let tree = rsx! {
        <div class="border-2 border-red-500 text-lg text-zinc-700">
            {text("Hello")}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_static_text_elements() {
    let tree = rsx! {
        <text class="text-lg text-zinc-700">
            "Hello"
        </text>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_dynamic_text_elements() {
    let title = "Continue reading";

    let tree = rsx! {
        <text class="text-lg text-zinc-700">
            {title}
        </text>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_dynamic_text_colors() {
    let ink = Color::rgb(32, 32, 32);

    let tree = rsx! {
        <text class="text-lg text-{color:ink}">
            "Hello"
        </text>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_dynamic_font_sizes() {
    let font_size = px(18);

    let tree = rsx! {
        <text class="text-{length:font_size}">
            "Hello"
        </text>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_dynamic_border_colors() {
    let border_color = Color::rgb(128, 128, 128);

    let tree = rsx! {
        <div class="border-2 border-{color:border_color}" />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_image_elements() {
    let source = ImageSource::new(ImageId::new(1), Size::new(px(120), px(180)));

    let tree = rsx! {
        <image
            source={source}
            class="w-24 h-32 object-cover"
        />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_arbitrary_image_dimensions() {
    let source = ImageSource::new(ImageId::new(1), Size::new(px(120), px(180)));

    let tree = rsx! {
        <image
            source={source}
            class="w-[110px] h-[160px] object-contain"
        />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_dynamic_image_dimensions() {
    let source = ImageSource::new(ImageId::new(1), Size::new(px(120), px(180)));

    let width = px(96);
    let height = px(128);

    let tree = rsx! {
        <image
            source={source}
            class="w-{length:width} h-{length:height} object-cover"
        />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_image_filters() {
    let source = ImageSource::new(ImageId::new(1), Size::new(px(120), px(180)));

    let tree = rsx! {
        <image
            source={source}
            class="w-24 h-32 object-cover grayscale invert"
        />
    };

    assert_into_element(tree);
}

#[component]
struct TestCard<'a> {
    title: &'a str,
    width: Pixels,
}

impl RenderOnce for TestCard<'_> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        div().w(self.width).child(self.title)
    }
}

#[test]
fn rsx_supports_custom_components() {
    let title = "Continue reading";
    let width = px(240);

    let tree = rsx! {
        <TestCard
            title={title}
            width={width}
        />
    };

    assert_into_element(tree);
}

#[component]
struct ShorthandCard<'a> {
    title: &'a str,
    #[prop(default)]
    selected: bool,
    #[prop(default)]
    chevron: bool,
}

impl RenderOnce for ShorthandCard<'_> {
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        let _ = (self.selected, self.chevron);
        div().child(self.title)
    }
}

#[test]
fn rsx_supports_component_prop_shorthands() {
    let title = "Settings";
    let selected = true;

    let tree = rsx! {
        <ShorthandCard {title} {selected} chevron />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_custom_components_as_children() {
    let title = "Continue reading";

    let tree = rsx! {
        <div class="flex flex-col gap-4">
            <TestCard
                title={title}
                width={px(240)}
            />

            <text class="text-sm text-zinc-500">
                "Recent"
            </text>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_conditionals() {
    let downloaded = false;
    let downloading = true;

    let tree = rsx! {
        {#if downloaded}
            <text>"Read"</text>
        {:else if downloading}
            <text>"Downloading..."</text>
        {:else}
            <text>"Download"</text>
        {/if}
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_nested_fragments() {
    let tree = rsx! {
        <div class="flex flex-col gap-2">
            <>
                <text>"First"</text>

                <>
                    <text>"Second"</text>
                    <text>"Third"</text>
                </>
            </>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_multiple_conditional_children() {
    let available = true;

    let tree = rsx! {
        <div class="flex flex-col gap-2">
            <text>"Before"</text>

            {#if available}
                <text>"Available"</text>
                <text>"Ready"</text>
            {:else}
                <text>"Unavailable"</text>
                <text>"Try again later"</text>
            {/if}

            <text>"After"</text>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_conditional_without_else() {
    let show_badge = true;

    let tree = rsx! {
        <div class="flex flex-col gap-2">
            <text>"Book"</text>

            {#if show_badge}
                <text>"New"</text>
            {/if}

            <text>"Footer"</text>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_fragments_inside_conditionals() {
    let expanded = true;

    let tree = rsx! {
        <div class="flex flex-col gap-2">
            {#if expanded}
                <>
                    <text>"Details"</text>
                    <text>"Metadata"</text>
                </>
            {:else}
                <text>"Collapsed"</text>
            {/if}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_each() {
    let books = ["Dune", "Neuromancer", "Foundation"];

    let tree = rsx! {
        <div class="flex flex-col gap-2">
            {#each books as book}
                <text>{book}</text>
            {/each}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_each_with_multiple_children() {
    let books = ["Dune", "Neuromancer"];

    let tree = rsx! {
        <div class="flex flex-col gap-2">
            {#each books as book}
                <text>{book}</text>
                <text>"Book"</text>
            {/each}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_each_index() {
    let books = ["Dune", "Neuromancer"];

    let tree = rsx! {
        <div>
            {#each books as book, index}
                {#if index == 0}
                    <text>{book}</text>
                    <text>"First"</text>
                {:else}
                    <text>{book}</text>
                {/if}
            {/each}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_each_else() {
    let books: [&str; 0] = [];

    let tree = rsx! {
        <div>
            {#each books as book}
                <text>{book}</text>
            {:else}
                <text>"No books"</text>
            {/each}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_nested_each() {
    let rows = [["A", "B"], ["C", "D"]];

    let tree = rsx! {
        <div>
            {#each rows as row}
                <div>
                    {#each row as value}
                        <text>{value}</text>
                    {/each}
                </div>
            {/each}
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_identity() {
    let book_id = 42_u64;

    let tree = rsx! {
        <div id={book_id}>
            <text id="title">"Book"</text>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_interaction_variants() {
    let tree = rsx! {
        <div
            id="button"
            focusable
            class="
                bg-white
                border-2
                p-2
                text-zinc-700

                focus:bg-zinc-100
                focus:border-black
                focus:p-3
                focus:text-black

                active:bg-zinc-200
                active:p-4
            "
        >
            <text>"Open book"</text>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_keyed_each_supports_interactive_root() {
    let books = [(1_u64, "Dune"), (2_u64, "Neuromancer")];

    let tree = rsx! {
        <div>
            {#each books as (id, title) (id)}
                <div
                    focusable
                    class="
                        bg-white
                        focus:bg-zinc-100
                        active:bg-zinc-200
                    "
                >
                    <text>{title}</text>
                </div>
            {/each}
        </div>
    };

    assert_into_element(tree);
}

struct TestPanel<C = NoChildren> {
    children: C,
}

struct TestPanelBuilder;

impl TestPanelBuilder {
    fn build(self) -> TestPanel<NoChildren> {
        TestPanel {
            children: NoChildren,
        }
    }
}

impl Component for TestPanel<NoChildren> {
    type Builder = TestPanelBuilder;

    fn builder() -> Self::Builder {
        TestPanelBuilder
    }
}

impl<C> ComponentChildren<C> for TestPanel<NoChildren>
where
    C: Children,
{
    type WithChildren = TestPanel<C>;

    fn with_children(self, children: C) -> Self::WithChildren {
        TestPanel { children }
    }
}

impl<C> RenderOnce for TestPanel<C>
where
    C: Children,
{
    fn render(self, _: &AppContext<'_>) -> impl IntoElement {
        rsx! {
            <div class="p-2">
                {self.children}
            </div>
        }
    }
}

#[test]
fn rsx_supports_component_children() {
    let tree = rsx! {
        <TestPanel>
            <text>"First"</text>
            <text>"Second"</text>
        </TestPanel>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_component_children_support_control_flow() {
    let visible = true;
    let labels = ["One", "Two", "Three"];

    let tree = rsx! {
        <TestPanel>
            <text>"Before"</text>

            {#if visible}
                <text>"Visible"</text>
            {/if}

            {#each labels as label}
                <text>{label}</text>
            {/each}

            <text>"After"</text>
        </TestPanel>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_component_with_children_can_still_be_self_closing() {
    let tree = rsx! {
        <TestPanel />
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_font_weights() {
    let tree = rsx! {
        <div>
            <text class="font-normal">"Normal"</text>
            <text class="font-bold">"Bold"</text>
            <text class="font-[650]">"Variable-like weight"</text>
        </div>
    };

    assert_into_element(tree);
}

#[derive(Debug, Clone, Copy)]
struct BookSelectedEvent;

struct EventView;

impl EventView {
    fn activated(&mut self, _: &ActivateEvent, _: &mut Context<'_, Self>) {}
    fn book_selected(&mut self, _: &BookSelectedEvent, _: &mut Context<'_, Self>) {}
}

impl Render for EventView {
    fn render(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let activate = cx.listener(Self::activated);
        let selected = cx.listener(Self::book_selected);

        rsx! {
            <div
                id="book"
                on:activate={activate}
                on:BookSelectedEvent={selected}
            />
        }
    }
}

#[test]
fn rsx_supports_builtin_and_typed_event_attributes() {
    let _ = EventView::render;
}

struct OptionalEventView {
    enabled: bool,
}

impl OptionalEventView {
    fn activated(&mut self, _: &ActivateEvent, _: &mut Context<'_, Self>) {}
    fn book_selected(&mut self, _: &BookSelectedEvent, _: &mut Context<'_, Self>) {}
}

impl Render for OptionalEventView {
    fn render(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let activate = self.enabled.then(|| cx.listener(Self::activated));
        let selected = self.enabled.then(|| cx.listener(Self::book_selected));

        rsx! {
            <div
                id="book"
                on:activate={activate}
                on:BookSelectedEvent={selected}
                class="bg-white active:bg-zinc-200"
            />
        }
    }
}

#[test]
fn rsx_event_attributes_accept_optional_listeners() {
    let _ = OptionalEventView::render;
}

#[derive(Clone, Copy)]
enum Shelf {
    Empty,
    Loading { percent: u8 },
    Books(usize),
}

#[test]
fn rsx_supports_root_match() {
    let shelf = Shelf::Books(3);

    let tree = rsx! {
        {#match shelf}
            {:case Shelf::Empty}
                <text>"No books"</text>
            {:case Shelf::Loading { percent }}
                <div class="flex">
                    <div class="w-{length:px(percent.into())}" />
                </div>
            {:case Shelf::Books(count) if count > 99}
                <TestCard title="Many books" width={px(240)} />
            {:case Shelf::Books(_)}
                <div />
        {/match}
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_match_children() {
    let shelf = Shelf::Loading { percent: 40 };

    let tree = rsx! {
        <div class="flex flex-col gap-2">
            <text>"Shelf"</text>

            {#match shelf}
                {:case Shelf::Empty}
                {:case Shelf::Loading { percent }}
                    <div class="w-{length:px(percent.into())}" />
                    <text>"Loading"</text>
                {:case Shelf::Books(count)}
                    {#each 0..count as index}
                        <div class="h-{length:px(index as i32)}" />
                    {/each}
            {/match}

            <text>"Footer"</text>
        </div>
    };

    assert_into_element(tree);
}

#[test]
fn rsx_supports_match_inside_each() {
    let shelves = [Shelf::Empty, Shelf::Books(2)];

    let tree = rsx! {
        <div class="flex flex-col">
            {#each shelves as shelf}
                {#match shelf}
                    {:case Shelf::Empty}
                        <text>"Empty"</text>
                    {:case _}
                        <div />
                {/match}
            {/each}
        </div>
    };

    assert_into_element(tree);
}
