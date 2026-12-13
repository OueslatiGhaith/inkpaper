use core::{any::TypeId, cell::Cell};

#[cfg(feature = "alloc")]
use alloc::boxed::Box;

use crate::{
    ActivateEvent, Context, DamageRegion, ElementId, Entity, EntityAccessError, EntityAllocError,
    EntityId, EventHit, EventTarget, FontFace, FontFamilyId, FontId, FontRegistryError, FrameArena,
    ImageId, ImageRegistryError, ImageResource, ImageSource, Invalidation, Listener, MountError,
    NodeId, Offset, PaintError, PaintReport, PaintResources, Painter, Point, Rect, ReleaseError,
    Render,
    RenderInvalidation, Size, TextMeasurer,
    callback::{CallbackArena, ListenerInvokeError},
    element::state::{ElementStateId, ElementStateTable, IdentityError},
    emitter::{self, EventTable},
    entity::{EntityArena, LeaseTable, ReleaseQueue, create_entity},
    global::{Global, GlobalAccessError, GlobalArena, GlobalMut, GlobalRef, GlobalSetError},
    interaction::{input::ActivationState, scroll::ScrollStateTable},
    pool::{MemoryStats, Pool},
    px,
    resources::RuntimeResources,
    runtime::root::RuntimeRoot,
};
#[cfg(feature = "metrics")]
use crate::{GlyphCacheMetrics, PerformanceMetrics, TextPaintMetrics};

mod api;
mod cx;
mod dependencies;
mod inspect;
mod root;

pub use api::{RenderRuntimeApi, ResourceRuntimeApi, RuntimeApi};
pub use inspect::{InspectedNode, InspectedNodeKind};
pub(crate) use cx::RuntimeCx;
pub(crate) use dependencies::{Dependencies, Source};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBuildError {
    RootNotSet,
    Mount(MountError),
    Identity(IdentityError),
}

impl From<MountError> for FrameBuildError {
    fn from(value: MountError) -> Self {
        Self::Mount(value)
    }
}

impl From<IdentityError> for FrameBuildError {
    fn from(value: IdentityError) -> Self {
        Self::Identity(value)
    }
}

/// a step of [`Runtime::prepare_frame_with`]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePhase {
    Rebuild,
    Layout,
}

/// the UI runtime. It keeps its tables in the [`Pool`] it is created with, and
/// `RESOURCES` holds render resources such as fonts and images.
pub struct Runtime<RESOURCES = ()> {
    entities: EntityArena,
    globals: GlobalArena,
    callbacks: CallbackArena,
    frame: FrameArena,
    element_states: ElementStateTable,
    scroll_states: ScrollStateTable,
    resources: RESOURCES,

    /// every entity needs to render again. Entities changed one at a time are marked
    /// in `entities`
    all_dirty: Cell<bool>,
    /// `all_dirty` was taken, and the next rebuild must render every entity
    full_rebuild_pending: Cell<bool>,
    /// whether a rebuild renders only the entities that need it
    partial_rebuilds: bool,
    /// what each entity read during its last render
    dependencies: Dependencies,
    /// the damage of the last rebuild, once the layout after it ran
    rebuild_damage: Option<DamageRegion>,
    /// the visual damage taken along with a rebuild, which its damage includes
    taken_visual_damage: Cell<DamageRegion>,
    visual_invalidation: Cell<RenderInvalidation>,
    frame_generation: u32,
    root_entity: Option<RuntimeRoot>,
    root: Option<NodeId>,
    activation: ActivationState,
    focused: Option<ElementStateId>,
    pending_scroll_into_view: Option<ElementStateId>,
    /// subscriptions, and the events emitted during the runtime call running now
    events: EventTable,
    /// the entities borrowed by references that contexts handed out
    leases: LeaseTable,
    /// the entities released and waiting to be dropped
    releases: ReleaseQueue,
    /// how many runtime calls that run user code are running, nested. Events are
    /// delivered when the outermost returns
    call_depth: Cell<u32>,
    /// the memory of the tables above. Declared last, so it is dropped after them
    pool: Pool,
}

/// counts a runtime call while it runs, even when it unwinds
struct CallDepth<'a>(&'a Cell<u32>);

impl<'a> CallDepth<'a> {
    fn enter(depth: &'a Cell<u32>) -> Self {
        depth.set(depth.get() + 1);

        Self(depth)
    }
}

impl Drop for CallDepth<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl<RESOURCES> Runtime<RESOURCES>
where
    RESOURCES: Default,
{
    /// a runtime that keeps its tables in `pool`
    pub fn new(pool: Pool) -> Self {
        let memory = pool.handle();

        Self {
            entities: EntityArena::new_in(memory),
            globals: GlobalArena::new_in(memory),
            callbacks: CallbackArena::new_in(memory),
            frame: FrameArena::new_in(memory),
            element_states: ElementStateTable::new_in(memory),
            scroll_states: ScrollStateTable::new_in(memory),
            resources: RESOURCES::default(),
            all_dirty: Cell::new(false),
            full_rebuild_pending: Cell::new(false),
            partial_rebuilds: false,
            dependencies: Dependencies::new_in(memory),
            rebuild_damage: None,
            taken_visual_damage: Cell::new(DamageRegion::none()),
            visual_invalidation: Cell::new(RenderInvalidation::none()),
            frame_generation: 0,
            root_entity: None,
            root: None,
            activation: ActivationState::default(),
            focused: None,
            pending_scroll_into_view: None,
            events: EventTable::new_in(memory),
            leases: LeaseTable::new_in(memory),
            releases: ReleaseQueue::new_in(memory),
            call_depth: Cell::new(0),
            pool,
        }
    }
}

impl<RESOURCES> Runtime<RESOURCES> {
    pub fn create<T>(
        &self,
        build: impl FnOnce(&mut Context<'_, T>) -> T,
    ) -> Result<Entity<T>, EntityAllocError>
    where
        T: 'static,
    {
        self.deliver_events_after(|| create_entity(self.runtime_cx(), build))
    }

    pub fn create_root<T>(
        &mut self,
        build: impl FnOnce(&mut Context<'_, T>) -> T,
    ) -> Result<Entity<T>, EntityAllocError>
    where
        T: Render,
    {
        let entity = self.create(build)?;
        self.set_root(entity);

        Ok(entity)
    }

    pub fn set_root<T>(&mut self, root: Entity<T>)
    where
        T: Render,
    {
        self.root_entity = Some(RuntimeRoot::from_entity(root));
        self.releases.set_root(root.entity_id());

        // changing the registered root requires a full rebuild, but keep the currently
        // mounted frame alive until that rebuild occurs.
        self.all_dirty.set(true);
    }

    pub fn update<T, R>(
        &self,
        entity: Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<'_, T>) -> R,
    ) -> Result<R, EntityAccessError>
    where
        T: 'static,
    {
        let cx = Context::new_in(entity, self.runtime_cx());

        self.deliver_events_after(|| entity.try_update(&cx, update))
    }

    fn runtime_cx(&self) -> RuntimeCx<'_> {
        RuntimeCx::new(
            &self.entities,
            &self.globals,
            &self.callbacks,
            &self.all_dirty,
        )
        .with_dependencies(&self.dependencies)
        .with_events(&self.events)
        .with_leases(&self.leases)
        .with_releases(&self.releases)
    }

    /// runs `call`, which runs user code, then delivers the events it emitted unless
    /// an outer runtime call still runs, which delivers them when it returns
    fn deliver_events_after<R>(&self, call: impl FnOnce() -> R) -> R {
        let depth = CallDepth::enter(&self.call_depth);
        let result = call();
        drop(depth);

        if self.call_depth.get() == 0 {
            emitter::deliver(&self.events, self.runtime_cx());
            self.drop_released();
        }

        result
    }

    /// releases `entity`, like [`Context::release`]. Outside a runtime call, it is
    /// dropped at once unless it is mounted in the frame.
    ///
    /// # Panics
    ///
    /// when the entity is gone, is the root, or the pool has no room. See
    /// [`Self::try_release`]
    #[track_caller]
    pub fn release<T>(&self, entity: Entity<T>) {
        if let Err(error) = self.try_release(entity) {
            panic!("could not release entity: {error:?}");
        }
    }

    pub fn try_release<T>(&self, entity: Entity<T>) -> Result<(), ReleaseError> {
        self.runtime_cx().release(entity.entity_id())?;

        if self.call_depth.get() == 0 {
            self.drop_released();
        }

        Ok(())
    }

    /// forgets what involved an entity that was just dropped: the callbacks it owns or
    /// that run on it, its subscriptions, and what it read or was read by. Events it
    /// emitted were delivered before it dropped
    fn forget_released(&self, entity: EntityId) {
        // SAFETY: entities drop only where no runtime call runs, so no callback does
        unsafe { self.callbacks.release_entity(entity) };
        self.events.forget(entity);
        self.dependencies.forget(entity);
        self.dependencies.forget_source(Source::Entity(entity));
    }

    /// drops the released entities that are neither borrowed nor mounted. Runs where
    /// no runtime call is running, so none is borrowed unless a host holds a guard
    fn drop_released(&self) {
        if self.releases.is_empty() {
            return;
        }

        self.releases.drain(|entity| {
            // a mounted entity waits for the rebuild that unmounts it
            if self.frame.entity_node(entity).is_some() {
                return false;
            }

            match self.entities.remove(entity) {
                Ok(()) => {
                    self.forget_released(entity);
                    true
                }
                // still being built, or borrowed
                Err(_) if self.entities.contains(entity) => false,
                Err(_) => true,
            }
        });
    }

    fn next_frame_generation(&mut self) -> u32 {
        let next = self.frame_generation.wrapping_add(1);

        if next == 0 {
            // `last_seen_frame` is u32, so don't allow old frame numbers to alias
            // after wrap around
            self.element_states.clear();
            self.frame_generation = 1;
        } else {
            self.frame_generation = next;
        }

        self.frame_generation
    }

    /// lets [`Self::rebuild`] render only the entities that were notified, keeping the
    /// rest of the frame. Off by default.
    ///
    /// an entity renders again when it notifies, or when an entity or global its last
    /// render read changes
    pub fn set_partial_rebuilds(&mut self, enabled: bool) {
        self.partial_rebuilds = enabled;
    }

    /// renders the frame again. With partial rebuilds on, only the entities that need
    /// to render do, unless every entity needs to. A partial rebuild that fails falls
    /// back to a full one
    pub fn rebuild(&mut self) -> Result<(), FrameBuildError> {
        let result = if self.can_rebuild_partially() && self.rebuild_partially().is_ok() {
            Ok(())
        } else {
            self.rebuild_fully()
        };

        // renders may emit too
        emitter::deliver(&self.events, self.runtime_cx());
        // the entities this rebuild unmounted can go
        self.drop_released();

        result
    }

    fn can_rebuild_partially(&self) -> bool {
        self.partial_rebuilds
            && self.root.is_some()
            && !self.all_dirty.get()
            && !self.full_rebuild_pending.get()
            && self.entities.has_pending_render()
            // element state ids would alias once the frame generation wraps
            && self.frame_generation < u32::MAX
    }

    fn rebuild_partially(&mut self) -> Result<(), FrameBuildError> {
        let root = self.root.ok_or(FrameBuildError::RootNotSet)?;
        let callbacks = self.callbacks.mark();
        self.rebuild_damage = None;

        self.visual_invalidation.set(RenderInvalidation::none());
        let generation = self.next_frame_generation();

        let runtime = RuntimeCx::new(
            &self.entities,
            &self.globals,
            &self.callbacks,
            &self.all_dirty,
        )
        .with_dependencies(&self.dependencies)
        .with_events(&self.events)
        .with_leases(&self.leases)
        .with_releases(&self.releases);
        let result = self
            .frame
            .rerender(root, runtime)
            .map_err(FrameBuildError::from)
            .and_then(|()| {
                self.frame
                    .resolve_rerendered_identities(&mut self.element_states, generation)?;
                self.scroll_states
                    .prepare(self.element_states.slot_count())?;

                Ok(())
            });

        // entities that need to render but aren't mounted render when they are
        self.entities.clear_pending();

        if let Err(error) = result {
            self.element_states.abort_frame(generation);

            return Err(error);
        }

        // the next rebuild has the room the old subtrees took
        self.root = Some(self.frame.compact(root));

        let stale = self.frame.stale_entities();
        for &entity in stale {
            self.callbacks.release_owner(entity, callbacks);
        }
        self.element_states
            .sweep_scopes(generation, |entity| stale.contains(&entity));
        self.reconcile_interaction_state();
        self.refresh_interaction_styles();
        self.frame.resolve_scroll_offsets(&self.scroll_states);

        Ok(())
    }

    fn rebuild_fully(&mut self) -> Result<(), FrameBuildError> {
        let root_entity = self.root_entity.ok_or(FrameBuildError::RootNotSet)?;

        self.root = None;
        self.frame.clear();

        // invalidate every CallbackId from the previous frame
        self.callbacks.reset();
        // consume the previous dirty request.
        // if render/event logic calls notify during this build, it becomes dirty again
        self.runtime_cx().clear_dirty();
        self.full_rebuild_pending.set(false);
        // every render records its reads again
        self.dependencies.clear();
        self.rebuild_damage = None;
        self.taken_visual_damage.set(DamageRegion::none());
        self.visual_invalidation.set(RenderInvalidation::none());
        let generation = self.next_frame_generation();

        let result = self.build_frame(root_entity, generation);

        match result {
            Ok(root_node) => {
                self.element_states.sweep(generation);
                self.root = Some(root_node);
                self.reconcile_interaction_state();
                self.refresh_interaction_styles();
                self.frame.resolve_scroll_offsets(&self.scroll_states);

                Ok(())
            }
            Err(error) => {
                // identity resolution may have partially touched persistent state
                self.element_states.abort_frame(generation);
                // never expose a partial frame
                self.frame.clear();
                // never keep callbacks registered by a failed render
                self.callbacks.reset();
                self.activation.cancel();
                self.visual_invalidation.set(RenderInvalidation::none());
                self.root = None;
                self.focused = None;
                self.pending_scroll_into_view = None;

                Err(error)
            }
        }
    }

    fn build_frame(
        &mut self,
        root: RuntimeRoot,
        generation: u32,
    ) -> Result<NodeId, FrameBuildError> {
        let runtime = RuntimeCx::new(
            &self.entities,
            &self.globals,
            &self.callbacks,
            &self.all_dirty,
        )
        .with_dependencies(&self.dependencies)
        .with_events(&self.events)
        .with_leases(&self.leases)
        .with_releases(&self.releases);
        let root_node = self.frame.mount_and_expand(root, runtime)?;

        self.frame
            .resolve_identities(root_node, &mut self.element_states, generation)?;
        self.scroll_states
            .prepare(self.element_states.slot_count())?;

        Ok(root_node)
    }

    #[cfg(test)]
    pub(crate) fn root_node(&self) -> Option<NodeId> {
        self.root
    }

    #[cfg(test)]
    pub(crate) fn frame(&self) -> &FrameArena {
        &self.frame
    }

    pub fn frame_node_count(&self) -> usize {
        self.frame.node_count()
    }

    pub fn frame_text_bytes_used(&self) -> usize {
        self.frame.text_bytes_used()
    }

    /// how many entity borrows contexts hold for the references they handed out
    #[cfg(test)]
    pub(crate) fn lease_count(&self) -> usize {
        self.leases.len()
    }

    /// how many callbacks are registered
    #[cfg(test)]
    pub(crate) fn callback_count(&self) -> usize {
        self.callbacks.live_count()
    }

    #[cfg(test)]
    pub(crate) fn subscription_count(&self) -> usize {
        self.events.subscription_count()
    }

    /// how many reads of entities and globals renders recorded
    #[cfg(test)]
    pub(crate) fn dependency_count(&self) -> usize {
        self.dependencies.len()
    }

    /// returns spare frame capacity to the pool while preserving the current frame.
    ///
    /// call after rebuilding a smaller screen, rather than after every frame. A table
    /// that can't move keeps its capacity
    pub fn shrink_frame_storage(&mut self) {
        self.frame.shrink_to_fit();
    }

    #[cfg(test)]
    pub(crate) fn is_dirty(&self) -> bool {
        self.invalidation() != Invalidation::None
    }

    #[cfg(test)]
    pub(crate) fn take_dirty(&self) -> bool {
        self.take_invalidation() != Invalidation::None
    }

    pub(crate) fn invoke<E>(
        &self,
        listener: Listener<E>,
        event: &E,
    ) -> Result<(), ListenerInvokeError>
    where
        E: 'static,
    {
        self.deliver_events_after(|| {
            self.callbacks
                .invoke_listener(listener, event, self.runtime_cx())
        })
    }

    pub fn layout_with_measurer(
        &mut self,
        viewport: Size,
        text_measurer: &dyn TextMeasurer,
    ) -> Option<Size> {
        let root = self.root?;
        let size = self.frame.layout(root, viewport, text_measurer);
        self.finish_layout(root);

        Some(size)
    }

    fn finish_layout(&mut self, root: NodeId) {
        self.frame
            .apply_initial_scroll_offsets(&mut self.scroll_states);
        self.frame.clamp_scroll_offset(&mut self.scroll_states);

        if let Some(element) = self.pending_scroll_into_view.take() {
            self.frame
                .scroll_element_into_view(root, element, &mut self.scroll_states);
        }

        if self.rebuild_damage.is_none() {
            self.rebuild_damage = Some(match self.frame.take_rerendered_damage(root) {
                Some(damage) => damage.merge(self.taken_visual_damage.get()),
                None => DamageRegion::full(),
            });
            self.taken_visual_damage.set(DamageRegion::none());
        }
    }

    /// the damage to paint after a rebuild and the layout that follows it.
    ///
    /// a full rebuild damages the whole viewport. After a partial rebuild, it is what the
    /// re-rendered entities painted before and paint now, along with the damage taken
    /// with the rebuild, unless the rest of the frame moved. Painters should use it
    /// in place of the damage of a taken [`Invalidation::Rebuild`]
    pub fn rebuild_damage(&self) -> DamageRegion {
        self.rebuild_damage.unwrap_or(DamageRegion::full())
    }

    #[cfg(test)]
    pub(crate) fn resources_mut(&mut self) -> &mut RESOURCES {
        &mut self.resources
    }

    pub fn paint<P>(&mut self, painter: &mut P) -> Result<Option<PaintReport>, PaintError<P::Error>>
    where
        RESOURCES: PaintResources,
        P: Painter,
    {
        let Some(root) = self.root else {
            return Ok(None);
        };

        let report = self.frame.paint_with_runtime(
            root,
            &self.entities,
            &self.callbacks,
            &mut self.resources,
            painter,
        )?;

        Ok(Some(report))
    }

    pub fn paint_with_damage<P>(
        &mut self,
        damage: DamageRegion,
        painter: &mut P,
    ) -> Result<Option<PaintReport>, PaintError<P::Error>>
    where
        RESOURCES: PaintResources,
        P: Painter,
    {
        let Some(root) = self.root else {
            return Ok(None);
        };

        let report = {
            let _span = inkpaper_trace::span!(target: "ui.render", "paint");
            self.frame.paint_with_runtime_and_damage(
                root,
                &self.entities,
                &self.callbacks,
                &mut self.resources,
                damage,
                painter,
            )?
        };

        #[cfg(feature = "metrics")]
        if inkpaper_trace::__private::enabled() {
            inkpaper_trace::record_metrics(&self.frame.performance_metrics());
            self.resources.emit_trace_metrics();
            self.frame.reset_performance_metrics();
            self.resources.reset_trace_metrics();
        }

        Ok(Some(report))
    }

    fn reconcile_interaction_state(&mut self) {
        if let Some(focused) = self.focused {
            let still_focusable = self
                .root
                .and_then(|root| self.frame.focus_target_for_element(root, focused))
                .is_some();

            if !still_focusable {
                self.focused = None;
                self.pending_scroll_into_view = None;
            }
        }

        if let Some(pending) = self.pending_scroll_into_view {
            let still_focusable = self
                .root
                .and_then(|root| self.frame.focus_target_for_element(root, pending))
                .is_some();

            if !still_focusable {
                self.pending_scroll_into_view = None;
            }
        }

        if let Some(pressed) = self.activation.pressed()
            && self.activation_target_for_element(pressed).is_none()
        {
            self.activation.cancel();
        }
    }

    pub fn focus_next(&mut self) -> bool {
        let Some(root) = self.root else {
            let invalidation = self.set_focus(None);
            self.invalidate_render(invalidation);
            return false;
        };

        let Some(target) = self.frame.next_focus_target(root, self.focused) else {
            let invalidation = self.set_focus(None);
            self.invalidate_render(invalidation);
            return false;
        };

        let invalidation = self.set_focus(Some(target.element));
        self.invalidate_render(invalidation);

        true
    }

    pub fn focus_previous(&mut self) -> bool {
        let Some(root) = self.root else {
            let invalidation = self.set_focus(None);
            self.invalidate_render(invalidation);
            return false;
        };

        let Some(target) = self.frame.previous_focus_target(root, self.focused) else {
            let invalidation = self.set_focus(None);
            self.invalidate_render(invalidation);
            return false;
        };

        let invalidation = self.set_focus(Some(target.element));
        self.invalidate_render(invalidation);

        true
    }

    pub fn clear_focus(&mut self) {
        let invalidation = self.set_focus(None);
        self.invalidate_render(invalidation);
    }

    pub fn activate_focused(&mut self) -> Result<bool, ListenerInvokeError> {
        let Some(target) = self.focused_target() else {
            return Ok(false);
        };

        self.activate(target)
    }

    /// Sends `target` an [`ActivateEvent`] carrying its element id.
    fn activate(&self, target: EventTarget) -> Result<bool, ListenerInvokeError> {
        self.dispatch_to_with(target, ActivateEvent::new)
    }

    fn invalidate_render(&self, invalidation: RenderInvalidation) {
        let current = self.visual_invalidation.get();
        self.visual_invalidation.set(current.merge(invalidation));
    }

    pub fn render_invalidation(&self) -> RenderInvalidation {
        let visual = self.visual_invalidation.get();
        if self.runtime_cx().is_dirty() {
            visual.merge(RenderInvalidation::full(Invalidation::Rebuild))
        } else {
            visual
        }
    }

    pub fn invalidation(&self) -> Invalidation {
        self.render_invalidation().kind()
    }

    pub fn damage(&self) -> DamageRegion {
        self.render_invalidation().damage()
    }

    #[cfg(feature = "metrics")]
    fn record_render_invalidation_metrics(&self, invalidation: RenderInvalidation) {
        if invalidation.is_none() {
            return;
        }

        let damage = invalidation.damage();
        self.frame.metrics.increment(|metrics| {
            metrics.render_invalidations_consumed += 1;
            if damage.is_full() {
                metrics.full_damage_invalidations += 1;
            } else {
                metrics.partial_damage_invalidations += 1;

                let rectangle_count = damage.len() as u64;
                metrics.damage_rectangles += rectangle_count;
            }
        });
    }

    pub fn take_render_invalidation(&self) -> RenderInvalidation {
        let visual = self.visual_invalidation.replace(RenderInvalidation::none());

        let runtime = self.runtime_cx();
        let application = if runtime.is_dirty() {
            // the next rebuild renders the taken entities
            if self.all_dirty.replace(false) {
                self.full_rebuild_pending.set(true);
            }
            self.taken_visual_damage
                .set(self.taken_visual_damage.get().merge(visual.damage()));
            self.entities.take_dirty();
            RenderInvalidation::full(Invalidation::Rebuild)
        } else {
            RenderInvalidation::none()
        };

        let invalidation = visual.merge(application);

        #[cfg(feature = "metrics")]
        self.record_render_invalidation_metrics(invalidation);

        invalidation
    }

    pub fn take_invalidation(&self) -> Invalidation {
        self.take_render_invalidation().kind()
    }

    fn refresh_interaction_styles(&mut self) {
        self.frame
            .set_interaction_state(self.focused, self.activation.pressed());

        if let Some(root) = self.root {
            self.frame.resolve_text_styles(root);
        }
    }

    fn focus_transition_invalidation(
        &self,
        previous: Option<ElementStateId>,
        next: Option<ElementStateId>,
    ) -> Invalidation {
        if previous == next {
            return Invalidation::None;
        }

        let mut invalidation = Invalidation::None;
        if let Some(previous) = previous {
            invalidation = invalidation.merge(self.frame.focused_style_invalidation(previous));
        }
        if let Some(next) = next {
            invalidation = invalidation.merge(self.frame.focused_style_invalidation(next));
        }

        invalidation
    }

    fn pressed_transition_invalidation(
        &self,
        previous: Option<ElementStateId>,
        next: Option<ElementStateId>,
    ) -> Invalidation {
        if previous == next {
            return Invalidation::None;
        }

        let mut invalidation = Invalidation::None;
        if let Some(previous) = previous {
            invalidation = invalidation.merge(self.frame.pressed_style_invalidation(previous));
        }
        if let Some(next) = next {
            invalidation = invalidation.merge(self.frame.pressed_style_invalidation(next));
        }

        invalidation
    }

    fn interaction_damage(
        &self,
        previous: Option<ElementStateId>,
        next: Option<ElementStateId>,
    ) -> Option<DamageRegion> {
        let root = self.root?;
        self.frame.visual_damage_for_element(root, previous, next)
    }

    fn finish_interaction_invalidation(
        &self,
        kind: Invalidation,
        before_damage: Option<DamageRegion>,
        previous: Option<ElementStateId>,
        next: Option<ElementStateId>,
    ) -> RenderInvalidation {
        match kind {
            Invalidation::None => RenderInvalidation::none(),
            Invalidation::Paint => {
                let Some(before_damage) = before_damage else {
                    return RenderInvalidation::full(Invalidation::Paint);
                };
                let Some(after_damage) = self.interaction_damage(previous, next) else {
                    return RenderInvalidation::full(Invalidation::Paint);
                };

                let damage = before_damage.merge(after_damage);
                if damage.is_none() {
                    RenderInvalidation::full(Invalidation::Paint)
                } else {
                    RenderInvalidation::damaged(Invalidation::Paint, damage)
                }
            }
            Invalidation::Layout => RenderInvalidation::full(Invalidation::Layout),
            Invalidation::Rebuild => RenderInvalidation::full(Invalidation::Rebuild),
        }
    }

    pub fn scroll_at(&mut self, position: Point, delta: Offset) -> bool {
        let Some(root) = self.root else {
            return false;
        };
        let Some(target) = self.frame.hit_test_scroll(root, position) else {
            return false;
        };

        let previous = self.scroll_states.offset(target.element);

        let next_x = if target.axes.horizontal() {
            (previous.x + delta.x).clamp(px(0), target.max_offset.x)
        } else {
            previous.x
        };
        let next_y = if target.axes.vertical() {
            (previous.y + delta.y).clamp(px(0), target.max_offset.y)
        } else {
            previous.y
        };

        let next = Offset::new(next_x, next_y);
        if next == previous {
            return false;
        }

        self.scroll_states.set_offset(target.element, next);
        self.frame.set_scroll_offset(target.node, next);

        if !target.damage.is_none() {
            self.invalidate_render(RenderInvalidation::damaged(
                Invalidation::Paint,
                target.damage,
            ));
        }

        true
    }

    fn scroll_element_into_view_now(&mut self, element: ElementStateId) -> DamageRegion {
        let Some(root) = self.root else {
            return DamageRegion::none();
        };
        self.frame
            .scroll_element_into_view(root, element, &mut self.scroll_states)
    }

    fn set_focus(&mut self, next: Option<ElementStateId>) -> RenderInvalidation {
        let previous = self.focused;
        if previous == next {
            if let Some(element) = next {
                let scroll_damage = self.scroll_element_into_view_now(element);
                if !scroll_damage.is_none() {
                    return RenderInvalidation::damaged(Invalidation::Paint, scroll_damage);
                }
            }

            return RenderInvalidation::none();
        }

        let kind = self.focus_transition_invalidation(previous, next);
        let before_damage = if kind == Invalidation::Paint {
            self.interaction_damage(previous, next)
        } else {
            None
        };

        self.focused = next;
        self.refresh_interaction_styles();
        self.pending_scroll_into_view = None;

        let mut invalidation =
            self.finish_interaction_invalidation(kind, before_damage, previous, next);
        let Some(element) = next else {
            return invalidation;
        };

        if matches!(kind, Invalidation::Layout | Invalidation::Rebuild) {
            // focus styling changed geometry, current frame bounds are stale,
            // so wait until layout has recomputed them
            self.pending_scroll_into_view = Some(element);
        } else {
            let scroll_damage = self.scroll_element_into_view_now(element);
            if !scroll_damage.is_none() {
                invalidation = invalidation.merge(RenderInvalidation::damaged(
                    Invalidation::Paint,
                    scroll_damage,
                ));
            }
        }

        invalidation
    }

    fn dispatch_to_node<E>(&self, node: NodeId, event: &E) -> Result<bool, ListenerInvokeError>
    where
        E: 'static,
    {
        let mut handled = false;

        for callback in self.frame.event_callbacks(node, TypeId::of::<E>()) {
            let listener = Listener::from_id(callback);
            self.invoke(listener, event)?;
            handled = true;
        }

        Ok(handled)
    }

    pub fn dispatch_to_focused<E>(&self, event: &E) -> Result<bool, ListenerInvokeError>
    where
        E: 'static,
    {
        let Some(target) = self.focused_target() else {
            return Ok(false);
        };

        self.dispatch_to(target, event)
    }

    pub fn dispatch_at<E>(&self, position: Point, event: &E) -> Result<bool, ListenerInvokeError>
    where
        E: 'static,
    {
        let Some(target) = self.target_at::<E>(position) else {
            return Ok(false);
        };

        self.dispatch_to(target, event)
    }

    /// Like [`Self::dispatch_at`], but builds the event from the id of the element
    /// that listens for it, so one listener can serve many elements.
    pub fn dispatch_at_with<E>(
        &self,
        position: Point,
        event: impl FnOnce(ElementId) -> E,
    ) -> Result<bool, ListenerInvokeError>
    where
        E: 'static,
    {
        let Some(target) = self.target_at::<E>(position) else {
            return Ok(false);
        };

        self.dispatch_to_with(target, event)
    }

    fn dispatch_to_with<E>(
        &self,
        target: EventTarget,
        event: impl FnOnce(ElementId) -> E,
    ) -> Result<bool, ListenerInvokeError>
    where
        E: 'static,
    {
        let Some(entry) = self.element_states.entry(target.element()) else {
            return Ok(false);
        };

        self.dispatch_to(target, &event(entry.key.local))
    }

    fn activation_target_for_element(&self, element: ElementStateId) -> Option<EventTarget> {
        let target = EventTarget::new(element);
        let node = self.node_for_target(target)?;

        self.frame
            .event_callbacks(node, TypeId::of::<ActivateEvent>())
            .next()?;

        Some(target)
    }

    fn activation_target_at(&self, position: Point) -> Option<EventTarget> {
        self.target_at::<ActivateEvent>(position)
    }

    fn set_pressed(&mut self, next: Option<ElementStateId>) -> RenderInvalidation {
        let previous = self.activation.pressed();
        if previous == next {
            return RenderInvalidation::none();
        }

        let kind = self.pressed_transition_invalidation(previous, next);
        let before_damage = if kind == Invalidation::Paint {
            self.interaction_damage(previous, next)
        } else {
            None
        };

        self.activation.set_pressed(next);
        self.refresh_interaction_styles();

        self.finish_interaction_invalidation(kind, before_damage, previous, next)
    }

    pub fn begin_activation_at(&mut self, position: Point) -> bool {
        let target = self.activation_target_at(position);
        let next = target.map(EventTarget::element);
        let invalidation = self.set_pressed(next);

        self.invalidate_render(invalidation);

        target.is_some()
    }

    pub fn complete_activation_at(&mut self, position: Point) -> Result<bool, ListenerInvokeError> {
        let Some(pressed) = self.activation.pressed() else {
            return Ok(false);
        };

        let target = self.activation_target_at(position);
        let activated = target.map(EventTarget::element) == Some(pressed);

        let pressed_invalidation = self.set_pressed(None);
        let focus_invalidation = if activated {
            self.set_focus(Some(pressed))
        } else {
            RenderInvalidation::none()
        };

        self.invalidate_render(pressed_invalidation.merge(focus_invalidation));

        let Some(target) = target.filter(|target| target.element() == pressed) else {
            return Ok(false);
        };

        self.activate(target)
    }

    pub fn cancel_activation(&mut self) {
        let invalidation = self.set_pressed(None);
        self.invalidate_render(invalidation);
    }

    pub fn begin_focused_activation(&mut self) -> bool {
        let target = self
            .focused
            .and_then(|element| self.activation_target_for_element(element));
        let next = target.map(EventTarget::element);
        let invalidation = self.set_pressed(next);

        self.invalidate_render(invalidation);

        next.is_some()
    }

    pub fn complete_focused_activation(&mut self) -> Result<bool, ListenerInvokeError> {
        let Some(pressed) = self.activation.pressed() else {
            return Ok(false);
        };
        let target = if self.focused == Some(pressed) {
            self.activation_target_for_element(pressed)
        } else {
            None
        };

        let invalidation = self.set_pressed(None);

        self.invalidate_render(invalidation);

        let Some(target) = target else {
            return Ok(false);
        };

        self.activate(target)
    }

    fn node_for_target(&self, target: EventTarget) -> Option<NodeId> {
        let root = self.root?;
        self.frame.node_for_element(root, target.element())
    }

    pub fn focused_target(&self) -> Option<EventTarget> {
        let focused = self.focused?;
        let target = EventTarget::new(focused);
        self.node_for_target(target)?;

        Some(target)
    }

    pub fn target_at<E>(&self, position: Point) -> Option<EventTarget>
    where
        E: 'static,
    {
        let root = self.root?;
        let (node, _) = self
            .frame
            .hit_test_event(root, position, TypeId::of::<E>())?;
        let element = self.frame.element_state_id(node)?;

        Some(EventTarget::new(element))
    }

    pub fn hit_at<E>(&self, position: Point) -> Option<EventHit>
    where
        E: 'static,
    {
        let root = self.root?;
        let (node, bounds) = self
            .frame
            .hit_test_event(root, position, TypeId::of::<E>())?;
        let element = self.frame.element_state_id(node)?;
        let entry = self.element_states.entry(element)?;

        Some(EventHit::new(
            EventTarget::new(element),
            entry.key.local,
            bounds,
        ))
    }

    pub fn dispatch_to<E>(
        &self,
        target: EventTarget,
        event: &E,
    ) -> Result<bool, ListenerInvokeError>
    where
        E: 'static,
    {
        let Some(node) = self.node_for_target(target) else {
            return Ok(false);
        };

        self.dispatch_to_node(node, event)
    }

    /// how much of the runtime's pool its tables use
    pub fn memory(&self) -> MemoryStats {
        self.pool.stats()
    }

    #[cfg(feature = "metrics")]
    pub fn reset_performance_metrics(&self) {
        self.frame.reset_performance_metrics();
    }

    #[cfg(feature = "metrics")]
    pub fn performance_metrics(&self) -> PerformanceMetrics {
        self.frame.performance_metrics()
    }

    pub fn set_global<G>(&mut self, value: G) -> Result<(), GlobalSetError>
    where
        G: Global,
    {
        self.globals.set(value)?;
        self.runtime_cx().global_changed(TypeId::of::<G>());

        Ok(())
    }

    pub fn has_global<G>(&self) -> bool
    where
        G: Global,
    {
        self.globals.contains::<G>()
    }

    pub fn try_global<G>(&self) -> Result<GlobalRef<'_, G>, GlobalAccessError>
    where
        G: Global,
    {
        GlobalRef::acquire(&self.globals)
    }

    pub fn global<G>(&self) -> GlobalRef<'_, G>
    where
        G: Global,
    {
        self.try_global::<G>()
            .unwrap_or_else(|_| panic!("requested global is not available"))
    }

    pub fn try_global_mut<G>(&self) -> Result<GlobalMut<'_, G>, GlobalAccessError>
    where
        G: Global,
    {
        GlobalMut::acquire(self.runtime_cx())
    }

    pub fn global_mut<G>(&self) -> GlobalMut<'_, G>
    where
        G: Global,
    {
        self.try_global_mut::<G>()
            .unwrap_or_else(|_| panic!("requested global is not available for mutation"))
    }

    pub fn global_count(&self) -> usize {
        self.globals.len()
    }
}

impl<RESOURCES> Runtime<RESOURCES>
where
    RESOURCES: TextMeasurer,
{
    pub fn layout(&mut self, viewport: Size) -> Option<Size> {
        let root = self.root?;
        let size = self.frame.layout(root, viewport, &self.resources);

        self.finish_layout(root);

        Some(size)
    }

    /// gets the next frame ready to paint: takes what changed since the last one,
    /// rebuilds and lays out as much as that needs, and returns the damage to paint,
    /// clipped to the viewport. Nothing to paint is [`DamageRegion::none`]
    pub fn prepare_frame(&mut self, viewport: Size) -> Result<DamageRegion, FrameBuildError> {
        self.prepare_frame_with(viewport, |_| ())
    }

    /// [`Self::prepare_frame`], calling `phase` as each step starts and dropping what it
    /// returns when the step ends, such as a trace span
    pub fn prepare_frame_with<G>(
        &mut self,
        viewport: Size,
        mut phase: impl FnMut(FramePhase) -> G,
    ) -> Result<DamageRegion, FrameBuildError> {
        let invalidation = self.take_render_invalidation();

        let damage = match invalidation.kind() {
            Invalidation::None => return Ok(DamageRegion::none()),
            Invalidation::Paint => invalidation.damage(),
            Invalidation::Layout => {
                let _span = inkpaper_trace::span!(target: "ui.render", "layout");
                let _phase = phase(FramePhase::Layout);
                self.layout(viewport).ok_or(FrameBuildError::RootNotSet)?;

                invalidation.damage()
            }
            Invalidation::Rebuild => {
                {
                    let _span = inkpaper_trace::span!(target: "ui.render", "rebuild");
                    let _phase = phase(FramePhase::Rebuild);
                    self.rebuild()?;
                }
                {
                    let _span = inkpaper_trace::span!(target: "ui.render", "layout");
                    let _phase = phase(FramePhase::Layout);
                    self.layout(viewport).ok_or(FrameBuildError::RootNotSet)?;
                }

                // a partial rebuild narrows the damage to what changed
                self.rebuild_damage()
            }
        };

        if self.root.is_none() {
            return Err(FrameBuildError::RootNotSet);
        }

        Ok(if damage.is_none() || damage.is_full() {
            damage
        } else {
            damage.clipped_to(Rect::new(Point::ZERO, viewport))
        })
    }
}

impl<
    'resource,
    const FONTS: usize,
    const GLYPH_SLOTS: usize,
    const GLYPH_BYTES: usize,
    const IMAGES: usize,
> Runtime<RuntimeResources<'resource, FONTS, GLYPH_SLOTS, GLYPH_BYTES, IMAGES>>
{
    pub fn register_font(
        &mut self,
        font: &'resource dyn FontFace,
    ) -> Result<FontId, FontRegistryError> {
        self.resources.register_font(font)
    }

    pub fn register_font_family(&mut self) -> Result<FontFamilyId, FontRegistryError> {
        self.resources.register_font_family()
    }

    pub fn register_font_face(
        &mut self,
        family: FontFamilyId,
        font: &'resource dyn FontFace,
    ) -> Result<FontId, FontRegistryError> {
        self.resources.register_font_face(family, font)
    }

    /// Registers a face the runtime owns. Everything is painted again, since
    /// text may now resolve to it.
    #[cfg(feature = "alloc")]
    pub fn register_owned_font_face(
        &mut self,
        family: FontFamilyId,
        font: Box<dyn FontFace>,
    ) -> Result<FontId, FontRegistryError> {
        let id = self.resources.register_owned_font_face(family, font)?;

        self.all_dirty.set(true);

        Ok(id)
    }

    /// Frees every owned face, and paints everything again without them.
    #[cfg(feature = "alloc")]
    pub fn clear_owned_font_faces(&mut self) {
        self.resources.clear_owned_font_faces();
        self.all_dirty.set(true);
    }

    pub fn register_image(
        &mut self,
        image: &'resource dyn ImageResource,
    ) -> Result<ImageSource, ImageRegistryError> {
        self.resources.register_image(image)
    }

    #[cfg(feature = "alloc")]
    pub fn register_owned_image(
        &mut self,
        image: Box<dyn ImageResource>,
    ) -> Result<ImageSource, ImageRegistryError> {
        let source = self.resources.register_owned_image(image)?;

        self.all_dirty.set(true);

        Ok(source)
    }

    pub fn unregister_image(&mut self, id: ImageId) -> bool {
        let removed = self.resources.unregister_image(id);

        if removed {
            self.all_dirty.set(true);
        }

        removed
    }

    #[cfg(feature = "alloc")]
    pub fn clear_owned_images(&mut self) {
        self.resources.clear_owned_images();
        self.all_dirty.set(true);
    }

    pub fn clear_glyph_cache(&mut self) {
        self.resources.clear_glyph_cache();
    }

    pub const fn glyph_cache_capacity_bytes(&self) -> usize {
        self.resources.glyph_cache_capacity_bytes()
    }

    pub const fn glyph_cache_used_bytes(&self) -> usize {
        self.resources.glyph_cache_used_bytes()
    }

    #[cfg(feature = "metrics")]
    pub fn reset_glyph_cache_metrics(&mut self) {
        self.resources.reset_glyph_cache_metrics();
    }

    #[cfg(feature = "metrics")]
    pub const fn glyph_cache_metrics(&self) -> GlyphCacheMetrics {
        self.resources.glyph_cache_metrics()
    }

    #[cfg(feature = "metrics")]
    pub fn reset_text_paint_metrics(&mut self) {
        self.resources.reset_text_paint_metrics();
    }

    #[cfg(feature = "metrics")]
    pub const fn text_paint_metrics(&self) -> TextPaintMetrics {
        self.resources.text_paint_metrics()
    }
}

#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod partial_tests;

#[cfg(test)]
mod tests {
    use crate::{pool::testing::pool, *};

    type TestRuntime = Runtime;

    struct Counter {
        value: i32,
    }

    struct Theme;

    impl Global for Theme {}

    impl Render for Counter {
        fn render(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
            if self.value < 0 {
                // a render that notifies keeps its entity dirty for the next frame
                cx.notify();
            }

            div()
        }
    }

    fn notify(runtime: &TestRuntime, entity: Entity<Counter>) {
        runtime
            .update(entity, |counter, cx| {
                counter.value += 1;
                cx.notify();
            })
            .unwrap();
    }

    #[test]
    fn notify_marks_only_the_notifying_entity() {
        let runtime = TestRuntime::new(pool());
        let first = runtime.create(|_| Counter { value: 0 }).unwrap();
        let second = runtime.create(|_| Counter { value: 0 }).unwrap();

        assert_eq!(runtime.invalidation(), Invalidation::None);

        notify(&runtime, first);

        assert!(runtime.entities.is_dirty(first.entity_id()));
        assert!(!runtime.entities.is_dirty(second.entity_id()));
        assert!(!runtime.all_dirty.get());
        assert_eq!(runtime.invalidation(), Invalidation::Rebuild);
    }

    #[test]
    fn taking_the_invalidation_clears_dirty_entities() {
        let runtime = TestRuntime::new(pool());
        let counter = runtime.create(|_| Counter { value: 0 }).unwrap();

        notify(&runtime, counter);

        assert_eq!(runtime.take_invalidation(), Invalidation::Rebuild);
        assert!(!runtime.entities.is_dirty(counter.entity_id()));
        assert_eq!(runtime.invalidation(), Invalidation::None);
    }

    #[test]
    fn global_changes_without_readers_mark_nothing() {
        let mut runtime = TestRuntime::new(pool());
        let counter = runtime.create(|_| Counter { value: 0 }).unwrap();

        runtime.set_global(Theme).unwrap();
        drop(runtime.global_mut::<Theme>());

        assert!(!runtime.all_dirty.get());
        assert!(!runtime.entities.is_dirty(counter.entity_id()));
        assert_eq!(runtime.invalidation(), Invalidation::None);
    }

    #[test]
    fn rebuild_clears_dirty_entities_except_those_notified_while_rendering() {
        let mut runtime = TestRuntime::new(pool());
        let root = runtime.create_root(|_| Counter { value: 0 }).unwrap();

        notify(&runtime, root);
        runtime.rebuild().unwrap();

        assert!(!runtime.entities.is_dirty(root.entity_id()));
        assert!(!runtime.all_dirty.get());
        assert_eq!(runtime.invalidation(), Invalidation::None);

        runtime
            .update(root, |counter, _| counter.value = -1)
            .unwrap();
        runtime.rebuild().unwrap();

        assert!(runtime.entities.is_dirty(root.entity_id()));
        assert_eq!(runtime.invalidation(), Invalidation::Rebuild);
    }
}
