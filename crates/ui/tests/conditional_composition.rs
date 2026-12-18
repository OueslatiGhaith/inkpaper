use std::{cell::Cell, rc::Rc};

use inkpaper_ui::prelude::*;

type TestRuntime = Runtime;

struct ConditionalChildren {
    show_footer: bool,
    highlighted: bool,
}

impl Render for ConditionalChildren {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .when(self.highlighted, |root| root.bg(Color::rgb(40, 50, 70)))
            .w_full()
            .child("Always")
            .when(self.show_footer, |root| root.child("Footer"))
    }
}

#[test]
fn when_can_change_the_concrete_builder_type() {
    let mut without_footer = TestRuntime::new(pool());

    without_footer
        .create_root(|_| ConditionalChildren {
            show_footer: false,
            highlighted: false,
        })
        .unwrap();

    without_footer.rebuild().unwrap();

    let nodes_without_footer = without_footer.frame_node_count();
    let text_without_footer = without_footer.frame_text_bytes_used();

    let mut with_footer = TestRuntime::new(pool());

    with_footer
        .create_root(|_| ConditionalChildren {
            show_footer: true,
            highlighted: true,
        })
        .unwrap();

    with_footer.rebuild().unwrap();

    assert_eq!(with_footer.frame_node_count(), nodes_without_footer + 1);
    assert_eq!(
        with_footer.frame_text_bytes_used(),
        text_without_footer + "Footer".len()
    );
}

struct OptionalContent {
    message: Option<&'static str>,
}

impl Render for OptionalContent {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .child("Status")
            .when_some(self.message, |root, message| root.child(message))
    }
}

#[test]
fn when_some_adds_content_only_for_some_values() {
    let mut without_message = TestRuntime::new(pool());

    without_message
        .create_root(|_| OptionalContent { message: None })
        .unwrap();

    without_message.rebuild().unwrap();

    let nodes_without_message = without_message.frame_node_count();
    let text_without_message = without_message.frame_text_bytes_used();

    let mut with_message = TestRuntime::new(pool());

    with_message
        .create_root(|_| OptionalContent {
            message: Some("Ready"),
        })
        .unwrap();

    with_message.rebuild().unwrap();

    assert_eq!(with_message.frame_node_count(), nodes_without_message + 1);
    assert_eq!(
        with_message.frame_text_bytes_used(),
        text_without_message + "Ready".len()
    );
}

struct InteractiveConditional {
    activations: Rc<Cell<u32>>,
    emphasized: bool,
}

impl InteractiveConditional {
    fn activated(&mut self, _: &ActivateEvent, _: &mut Context<'_, Self>) {
        self.activations
            .set(self.activations.get().saturating_add(1));
    }
}

impl Render for InteractiveConditional {
    fn render(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let activated = cx.listener(Self::activated);

        div().child(
            div()
                .w(px(60))
                .h(px(20))
                .bg(Color::rgb(40, 60, 90))
                .when(self.emphasized, |button| {
                    button.border(px(1)).border_color(Color::WHITE)
                })
                .id("button")
                .when(self.emphasized, |button| {
                    button.when_focused(|style| style.border_color(Color::WHITE))
                })
                .on_activate(activated),
        )
    }
}

#[test]
fn conditional_composition_preserves_interaction_capabilities() {
    let activations = Rc::new(Cell::new(0));
    let mut runtime = TestRuntime::new(pool());

    runtime
        .create_root({
            let activations = activations.clone();

            move |_| InteractiveConditional {
                activations,
                emphasized: true,
            }
        })
        .unwrap();

    runtime.rebuild().unwrap();

    assert!(runtime.focus_next());
    runtime.take_invalidation();

    assert!(runtime.begin_focused_activation());
    runtime.take_invalidation();

    assert!(runtime.complete_focused_activation().unwrap());
    assert_eq!(activations.get(), 1);
}

/// a pool large enough for this file's runtimes, over leaked memory
fn pool() -> inkpaper_ui::Pool {
    inkpaper_ui::Pool::new(Box::leak(Box::<[u8]>::new_uninit_slice(256 * 1024)))
}

#[derive(Clone, Copy)]
enum Download {
    Idle,
    Running { percent: u8 },
    Failed,
}

struct MatchedContent {
    download: Download,
}

impl Render for MatchedContent {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        rsx! {
            <div>
                <text>"Status"</text>

                {#match self.download}
                    {:case Download::Idle}
                    {:case Download::Running { percent } if percent >= 100}
                        <text>"Done"</text>
                    {:case Download::Running { .. }}
                        <text>"Running"</text>
                        <text>"Cancel"</text>
                    {:case Download::Failed}
                        <div>
                            <text>"Failed"</text>
                        </div>
                {/match}
            </div>
        }
    }
}

#[test]
fn match_renders_only_the_matching_arm() {
    let render = |download| {
        let mut runtime = TestRuntime::new(pool());
        runtime
            .create_root(move |_| MatchedContent { download })
            .unwrap();
        runtime.rebuild().unwrap();

        (runtime.frame_node_count(), runtime.frame_text_bytes_used())
    };

    let (idle_nodes, idle_text) = render(Download::Idle);
    let status = idle_text;

    assert_eq!(
        render(Download::Running { percent: 100 }),
        (idle_nodes + 1, status + "Done".len())
    );
    assert_eq!(
        render(Download::Running { percent: 40 }),
        (idle_nodes + 2, status + "Running".len() + "Cancel".len())
    );
    assert_eq!(
        render(Download::Failed),
        (idle_nodes + 2, status + "Failed".len())
    );
}

struct RsxOptionalChild {
    subtitle: Option<&'static str>,
}

impl Render for RsxOptionalChild {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        let subtitle = self.subtitle.map(|value| {
            rsx! {
                <text>{value}</text>
            }
        });

        rsx! {
            <div>
                <text>"Title"</text>
                {subtitle}
            </div>
        }
    }
}

#[test]
fn rsx_mounts_option_children_without_placeholder_nodes() {
    let render = |subtitle| {
        let mut runtime = TestRuntime::new(pool());
        runtime
            .create_root(move |_| RsxOptionalChild { subtitle })
            .unwrap();
        runtime.rebuild().unwrap();

        (runtime.frame_node_count(), runtime.frame_text_bytes_used())
    };

    let (without_nodes, without_text) = render(None);
    let (with_nodes, with_text) = render(Some("Subtitle"));

    assert_eq!(with_nodes, without_nodes + 1);
    assert_eq!(with_text, without_text + "Subtitle".len());
}

struct RsxChildrenWrapper<C = NoChildren> {
    children: C,
}

impl<C> RenderOnce for RsxChildrenWrapper<C>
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

struct RsxChildrenHost {
    include_extra: bool,
}

impl Render for RsxChildrenHost {
    fn render(&mut self, _: &mut Context<'_, Self>) -> impl IntoElement {
        let include_extra = self.include_extra;
        let children = inkpaper_ui::ChildrenFn::new(move |parent, cx| {
            inkpaper_ui::mount_child(parent, text("First"), cx)?;
            if include_extra {
                inkpaper_ui::mount_child(parent, text("Second"), cx)?;
            }
            Ok(())
        });

        rsx! {
            <div>
                {RsxChildrenWrapper { children }}
            </div>
        }
    }
}

#[test]
fn rsx_mounts_generic_children_directly() {
    let render = |include_extra| {
        let mut runtime = TestRuntime::new(pool());
        runtime
            .create_root(move |_| RsxChildrenHost { include_extra })
            .unwrap();
        runtime.rebuild().unwrap();

        (runtime.frame_node_count(), runtime.frame_text_bytes_used())
    };

    let (base_nodes, base_text) = render(false);
    let (extra_nodes, extra_text) = render(true);

    assert_eq!(base_text, "First".len());
    assert_eq!(extra_nodes, base_nodes + 1);
    assert_eq!(extra_text, base_text + "Second".len());
}
