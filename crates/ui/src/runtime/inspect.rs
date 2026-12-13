use crate::{
    ElementId, NodeId, Rect, Runtime,
    frame::NodeKind,
    rendering::visual::ClipRegion,
};

/// The kind of a laid-out UI node reported by [`Runtime::visit_visual_nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectedNodeKind {
    Div,
    Text,
    Image,
    Svg,
    Canvas,
    Entity,
}

/// Read-only view of one node in the laid-out visual tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectedNode<'a> {
    pub node: NodeId,
    pub depth: u16,
    pub kind: InspectedNodeKind,
    pub id: Option<ElementId>,
    /// Scroll-adjusted bounds in viewport coordinates.
    pub bounds: Rect,
    /// Clipped visible portion of [`Self::bounds`], or `None` when fully clipped or empty.
    pub visible_bounds: Option<Rect>,
    /// True when the node has any registered event listener.
    pub interactive: bool,
    pub focusable: bool,
    pub scrollable: bool,
    pub text: Option<&'a str>,
}

impl<RESOURCES> Runtime<RESOURCES> {
    /// Walks the current laid-out visual tree in paint order, yielding scroll-adjusted
    /// and clipped bounds for every mounted node.
    pub fn visit_visual_nodes(&self, mut visitor: impl FnMut(InspectedNode<'_>)) {
        let Some(root) = self.root else {
            return;
        };

        for visual in self.frame.visual_nodes(root) {
            let node_id = visual.node();
            let node = self.frame.node(node_id);

            let (kind, text) = match node.kind {
                NodeKind::Div { .. } => (InspectedNodeKind::Div, None),
                NodeKind::Text { text, .. } => {
                    (InspectedNodeKind::Text, Some(self.frame.text(text)))
                }
                NodeKind::Image { .. } => (InspectedNodeKind::Image, None),
                NodeKind::Svg { .. } => (InspectedNodeKind::Svg, None),
                NodeKind::Canvas { .. } => (InspectedNodeKind::Canvas, None),
                NodeKind::Entity { .. } => (InspectedNodeKind::Entity, None),
            };

            let bounds = visual.bounds();
            let visible_bounds = if bounds.width().is_non_positive()
                || bounds.height().is_non_positive()
            {
                None
            } else {
                match visual.clip_region() {
                    ClipRegion::Unbounded => Some(bounds),
                    ClipRegion::Rect(clip) => bounds.intersection(clip),
                    ClipRegion::Empty => None,
                }
            };

            let interaction = self.frame.interaction(node_id);
            let mut depth = 0u16;
            let mut cursor = node.parent;
            while let Some(parent) = cursor {
                depth = depth.saturating_add(1);
                cursor = self.frame.node(parent).parent;
            }

            visitor(InspectedNode {
                node: node_id,
                depth,
                kind,
                id: self.frame.element_id(node_id),
                bounds,
                visible_bounds,
                interactive: node.event_bindings.len() > 0,
                focusable: interaction.focusable,
                scrollable: interaction.scroll_axes.any(),
                text,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::{string::String, vec::Vec};

    use crate::{
        ActivateEvent, AvailableSpace, Context, ElementId, IdentifiableElementExt,
        InspectedNodeKind, IntoElement, ParentElement, Render, ResolvedTextStyle, Runtime, Size,
        StatefulInteractiveElementExt, Styled, TextMeasurer, div, pool::testing::pool, px, text,
    };

    #[derive(Default)]
    struct FixedMeasurer;

    impl TextMeasurer for FixedMeasurer {
        fn measure_text(
            &self,
            text: &str,
            _style: ResolvedTextStyle,
            _available_width: AvailableSpace,
        ) -> Size {
            Size::new(px((text.len() as i32) * 8), px(16))
        }
    }

    struct SampleView;

    impl Render for SampleView {
        fn render(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
            let noop = cx.listener(|_: &mut Self, _: &ActivateEvent, _| {});
            div()
                .w(px(480))
                .h(px(800))
                .child(
                    div()
                        .id(("row", 2u32))
                        .w(px(200))
                        .h(px(50))
                        .on_activate(noop)
                        .child(text("Open Book")),
                )
                .child(text("Footer"))
        }
    }

    #[test]
    fn visit_visual_nodes_reports_ids_bounds_interaction_and_text() {
        let mut runtime = Runtime::<FixedMeasurer>::new(pool());
        runtime.create_root(|_| SampleView).unwrap();
        runtime
            .prepare_frame(Size::new(px(480), px(800)))
            .unwrap();

        let mut rows = Vec::new();
        runtime.visit_visual_nodes(|node| {
            rows.push((
                node.kind,
                node.id,
                node.interactive,
                node.visible_bounds,
                node.text.map(String::from),
            ));
        });

        let button = rows
            .iter()
            .find(|(_, id, _, _, _)| id.is_some_and(|id| id.matches_str("row:2")))
            .expect("interactive row should be visited");
        assert_eq!(button.0, InspectedNodeKind::Div);
        assert!(button.2);
        let bounds = button.3.expect("button should be visible");
        assert_eq!(bounds.width(), px(200));
        assert_eq!(bounds.height(), px(50));

        assert!(
            rows.iter()
                .any(|(kind, _, _, _, txt)| *kind == InspectedNodeKind::Text
                    && txt.as_deref() == Some("Open Book"))
        );
        assert!(
            rows.iter()
                .any(|(kind, _, _, _, txt)| *kind == InspectedNodeKind::Text
                    && txt.as_deref() == Some("Footer"))
        );
    }

    #[test]
    fn element_id_matches_str_and_displays() {
        use alloc::format;

        let name = ElementId::Name("settings");
        assert!(name.matches_str("settings"));
        assert!(!name.matches_str("settings:0"));
        assert_eq!(format!("{name}"), "settings");

        let val = ElementId::Value(42);
        assert!(val.matches_str("42"));
        assert!(!val.matches_str("43"));
        assert_eq!(format!("{val}"), "42");

        let named = ElementId::NamedValue("row", 7);
        assert!(named.matches_str("row:7"));
        assert!(!named.matches_str("row:8"));
        assert!(!named.matches_str("row"));
        assert_eq!(format!("{named}"), "row:7");
    }
}
