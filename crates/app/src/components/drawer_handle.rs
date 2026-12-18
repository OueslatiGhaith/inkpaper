use inkpaper_ui::prelude::*;

/// The FreeInk drawer handle bar. Callers position it on their sheet.
#[component]
pub(crate) fn DrawerHandle() -> impl IntoElement {
    rsx! {
        <div class="w-[72px] h-[5px] rounded-md bg-black" />
    }
}
