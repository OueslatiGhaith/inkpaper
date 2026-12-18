use alloc::format;
use inkpaper_ui::prelude::*;

/// Where a paged list is, as "page/count".
#[component]
pub(crate) fn PageNumber(page: usize, page_count: usize) -> impl IntoElement {
    let label = format!("{}/{}", page + 1, page_count);

    rsx! {
        <text class="text-base no-wrap">
            {label}
        </text>
    }
}
