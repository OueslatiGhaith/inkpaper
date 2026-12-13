#[cfg(feature = "metrics")]
use core::cell::Cell;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, inkpaper_trace::TraceMetrics)]
#[trace(target = "ui", skip_zero)]
pub struct PerformanceMetrics {
    #[trace(group = "render")]
    pub entity_render_calls: u64,
    #[trace(group = "render")]
    pub nodes_mounted: u64,

    #[trace(group = "layout")]
    pub measure_node_calls: u64,
    #[trace(group = "layout")]
    pub measurement_cache_hits: u64,
    #[trace(group = "layout")]
    pub measurement_cache_misses: u64,
    #[trace(group = "layout")]
    pub text_measurements: u64,
    #[trace(group = "layout")]
    pub flex_base_main_size_calls: u64,
    #[trace(group = "layout")]
    pub flex_item_main_size_calls: u64,
    #[trace(group = "layout")]
    pub flex_sibling_visits: u64,
    #[trace(group = "layout")]
    pub nodes_laid_out: u64,

    #[trace(group = "visual")]
    pub visual_traversal_passes: u64,
    #[trace(group = "visual")]
    pub visual_traversal_nodes: u64,
    #[trace(group = "visual")]
    pub visual_context_derivations: u64,
    #[trace(group = "visual")]
    pub visual_clip_intersections: u64,

    #[trace(group = "visual")]
    pub visual_ancestor_pushes: u64,
    #[trace(group = "visual")]
    pub visual_ancestor_pops: u64,
    #[trace(group = "visual")]
    pub visual_ancestor_depth_peak: u64,

    #[trace(group = "visual")]
    pub visual_context_stack_pushes: u64,
    #[trace(group = "visual")]
    pub visual_context_stack_pops: u64,
    #[trace(group = "visual")]
    pub visual_context_stack_depth_peak: u64,
    #[trace(group = "visual")]
    pub visual_context_stack_overflows: u64,
    #[trace(group = "visual")]
    pub visual_context_recomputations: u64,

    #[trace(group = "visual")]
    pub visual_bounds_ancestor_visits: u64,
    #[trace(group = "visual")]
    pub scroll_into_view_ancestor_visits: u64,

    #[trace(group = "damage")]
    pub render_invalidations_consumed: u64,
    #[trace(group = "damage")]
    pub full_damage_invalidations: u64,
    #[trace(group = "damage")]
    pub partial_damage_invalidations: u64,
    #[trace(group = "damage")]
    pub damage_rectangles: u64,

    #[trace(group = "damage")]
    pub damage_culled_nodes: u64,
    #[trace(group = "damage")]
    pub damage_pruned_subtrees: u64,
    #[trace(group = "damage")]
    pub damage_extent_pruned_subtrees: u64,
    #[trace(group = "damage")]
    pub damage_pruned_sibling_runs: u64,
    #[trace(group = "damage")]
    pub damage_pruned_sibling_prefixes: u64,
    #[trace(group = "damage")]
    pub damage_prefix_search_steps: u64,
    #[trace(group = "damage")]
    pub damage_clip_paints: u64,

    #[trace(group = "visual")]
    pub visual_nodes_visited: u64,
    #[trace(group = "visual")]
    pub visible_nodes: u64,
    #[trace(group = "paint")]
    pub nodes_painted: u64,
}

#[cfg(feature = "metrics")]
#[derive(Debug, Default)]
pub(crate) struct PerformanceMetricsCell {
    value: Cell<PerformanceMetrics>,
}

#[cfg(feature = "metrics")]
impl PerformanceMetricsCell {
    pub(crate) fn reset(&self) {
        self.value.set(PerformanceMetrics::default());
    }

    pub(crate) fn snapshot(&self) -> PerformanceMetrics {
        self.value.get()
    }

    pub(crate) fn increment(&self, update: impl FnOnce(&mut PerformanceMetrics)) {
        let mut metrics = self.value.get();

        update(&mut metrics);

        self.value.set(metrics);
    }
}

macro_rules! count_metric {
    ($frame:expr, $field:ident) => {{
        #[cfg(feature = "metrics")]
        {
            $frame.metrics.increment(|metrics| {
                metrics.$field = metrics.$field.saturating_add(1);
            });
        }
    }};
}

macro_rules! increment_metric {
    ($metric:expr) => {
        #[cfg(feature = "metrics")]
        {
            $metric = $metric.saturating_add(1);
        }
    };

    ($metric:expr, $amount:expr) => {
        #[cfg(feature = "metrics")]
        {
            $metric = $metric.saturating_add($amount);
        }
    };
}

pub(crate) use {count_metric, increment_metric};
