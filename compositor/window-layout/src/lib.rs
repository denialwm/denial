//! Pluggable desktop window-layout algorithms.
//!
//! Layout implementations deliberately know nothing about Wayland, Smithay
//! windows, focus, or client configuration. The frontend adapter translates
//! compositor lifecycle events into stable window/output IDs and applies the
//! returned rectangles. A new layout therefore only needs to implement
//! [`WindowLayout`] and be added to [`create_window_layout`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

pub mod keyboard_resize;

use std::collections::HashMap;
use std::fmt::Debug;

use denial_core::topology::OutputId;
use smithay::utils::{Logical, Point, Rectangle, Size};

/// The largest window side the compositor accepts: its texture and atlas limit.
pub const MAX_WINDOW_DIMENSION: i32 = 16_384;

/// Applies the client-provided XDG size hints without ever constructing the
/// inverted range that [`Ord::clamp`] rejects. Zero means "unbounded" for the
/// maximum size; negative hints and a maximum smaller than the minimum are
/// treated conservatively instead of allowing a client request to panic the
/// compositor. Client hints can never raise the result above the compositor's
/// texture and atlas dimension limit.
pub fn constrain_dimension(requested: i32, minimum: i32, maximum: i32) -> i32 {
    let lower = minimum.clamp(1, MAX_WINDOW_DIMENSION);
    let upper = if maximum == 0 {
        MAX_WINDOW_DIMENSION
    } else if maximum < lower {
        lower
    } else {
        maximum.min(MAX_WINDOW_DIMENSION)
    };
    requested.max(lower).min(upper)
}

/// The single ownership identity for a managed layout leaf.
///
/// Physical output and virtual workspace used to be folded into a synthetic
/// `OutputId`, while the frontend independently cached the same information.
/// Keeping the pair explicit lets every layout mutation expose and reconcile
/// its authoritative ownership without decoding geometry or duplicating state.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct LayoutSpace {
    pub output: OutputId,
    pub workspace: u8,
}

impl LayoutSpace {
    pub const fn new(output: OutputId, workspace: u8) -> Self {
        Self { output, workspace }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WindowLayoutKind {
    #[default]
    Stacking,
    Dwindle,
    Scrolling,
}

impl WindowLayoutKind {
    pub const fn settings_name(self) -> &'static str {
        match self {
            Self::Stacking => "stacking",
            Self::Dwindle => "dwindle",
            Self::Scrolling => "scrolling",
        }
    }

    pub fn from_settings_name(name: &str) -> Option<Self> {
        match name {
            "stacking" => Some(Self::Stacking),
            "dwindle" => Some(Self::Dwindle),
            "scrolling" => Some(Self::Scrolling),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayoutInsertion<WindowId> {
    pub window: WindowId,
    pub space: LayoutSpace,
    /// The focused window on the destination output, when one is available.
    pub anchor: Option<WindowId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayoutPlacement<WindowId> {
    pub window: WindowId,
    pub geometry: Rectangle<i32, Logical>,
}

/// One internal split seam between two subtrees of a binary split tree.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutDivider<WindowId> {
    /// Stable path from the root split: low 6 bits hold depth (0 for root),
    /// higher bits hold branch steps (0 = first, 1 = second).
    pub path: u64,
    pub axis: LayoutAxis,
    pub ratio: f64,
    /// The gap rectangle between the first and second subtrees.
    pub geometry: Rectangle<i32, Logical>,
    /// The enclosing rectangle of the split node itself.
    pub bounds: Rectangle<i32, Logical>,
    pub first_window: WindowId,
    pub second_window: WindowId,
}

/// Minimum and maximum split ratio accepted by manual divider resizes.
pub const MIN_SPLIT_RATIO: f64 = 0.15;
pub const MAX_SPLIT_RATIO: f64 = 0.85;

/// Reusable binary-space-partitioning split tree built on the same
/// `DwindleNode` algorithm used by desktop Dwindle tiling.
#[derive(Clone, Debug)]
pub struct SplitTree<WindowId> {
    root: Option<DwindleNode<WindowId>>,
    minimum_sizes: Vec<(WindowId, Size<i32, Logical>)>,
}

impl<WindowId> SplitTree<WindowId>
where
    WindowId: Clone + Eq,
{
    /// Creates a two-window split. When `adaptive_axis` is true, `axis` stays
    /// unpinned so portrait/landscape rotation automatically flips vertical
    /// and horizontal splits while keeping sibling order and ratio.
    pub fn new_pair(
        target: WindowId,
        joining: WindowId,
        direction: Option<LayoutDirection>,
        adaptive_axis: bool,
    ) -> Self {
        let inserts_first = direction.is_some_and(LayoutDirection::inserts_first);
        let (first, second) = if inserts_first {
            (joining, target)
        } else {
            (target, joining)
        };
        let axis = if adaptive_axis {
            None
        } else {
            direction.map(LayoutDirection::split_axis)
        };
        Self {
            root: Some(DwindleNode::Split {
                axis,
                ratio: 0.5,
                first: Box::new(DwindleNode::Window(first)),
                second: Box::new(DwindleNode::Window(second)),
            }),
            minimum_sizes: Vec::new(),
        }
    }

    pub fn contains(&self, window: &WindowId) -> bool {
        self.root.as_ref().is_some_and(|root| root.contains(window))
    }

    pub fn leaf_count(&self) -> usize {
        self.root.as_ref().map_or(0, DwindleNode::leaf_count)
    }

    pub fn window_ids(&self) -> Vec<WindowId> {
        self.root.as_ref().map_or_else(Vec::new, DwindleNode::window_ids)
    }

    /// Splits `target` by inserting `window` beside it in `direction`.
    /// When `pin_axis` is false, the new split adapts to its container aspect.
    pub fn split_beside(
        &mut self,
        target: &WindowId,
        window: WindowId,
        direction: Option<LayoutDirection>,
        pin_axis: bool,
    ) -> bool {
        if self.contains(&window) {
            return false;
        }
        let Some(root) = self.root.as_mut() else {
            return false;
        };
        match direction {
            Some(direction) if pin_axis => root.split_window_beside(target, window, direction),
            Some(direction) => root.split_window_adaptive(target, window, direction.inserts_first()),
            None => root.split_window(target, window),
        }
    }

    pub fn remove(&mut self, window: &WindowId) -> bool {
        let Some(root) = self.root.take() else {
            return false;
        };
        let (next, removed) = root.remove(window);
        self.root = next;
        if removed {
            remove_layout_minimum_size(&mut self.minimum_sizes, window);
        }
        removed
    }

    pub fn update_minimum_size(&mut self, window: &WindowId, minimum: Size<i32, Logical>) -> bool {
        self.contains(window)
            && update_layout_minimum_size(&mut self.minimum_sizes, window, minimum)
    }

    pub fn set_divider_ratio(&mut self, path: u64, ratio: f64) -> bool {
        if !ratio.is_finite() {
            return false;
        }
        let clamped = ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
        self.root
            .as_mut()
            .is_some_and(|root| root.set_divider_ratio(path, clamped))
    }

    pub fn arrange_with_dividers(
        &self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
    ) -> (Vec<LayoutPlacement<WindowId>>, Vec<LayoutDivider<WindowId>>) {
        let Some(root) = self.root.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let mut placements = Vec::new();
        let mut dividers = Vec::new();
        root.arrange_with_dividers(
            work_area,
            gap.max(0),
            &self.minimum_sizes,
            &mut placements,
            &mut dividers,
        );
        (placements, dividers)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LayoutAxis {
    #[default]
    Horizontal,
    Vertical,
}

impl LayoutAxis {
    pub const fn main_extent(self, geometry: Rectangle<i32, Logical>) -> i32 {
        match self {
            Self::Horizontal => geometry.size.w,
            Self::Vertical => geometry.size.h,
        }
    }

    const fn main_size(self, size: Size<i32, Logical>) -> i32 {
        match self {
            Self::Horizontal => size.w,
            Self::Vertical => size.h,
        }
    }

    const fn main_location(self, geometry: Rectangle<i32, Logical>) -> i32 {
        match self {
            Self::Horizontal => geometry.loc.x,
            Self::Vertical => geometry.loc.y,
        }
    }

    fn tile_geometry(
        self,
        work_area: Rectangle<i32, Logical>,
        main_location: i32,
        main_extent: i32,
    ) -> Rectangle<i32, Logical> {
        match self {
            Self::Horizontal => Rectangle::new(
                Point::from((main_location, work_area.loc.y)),
                Size::from((main_extent, work_area.size.h)),
            ),
            Self::Vertical => Rectangle::new(
                Point::from((work_area.loc.x, main_location)),
                Size::from((work_area.size.w, main_extent)),
            ),
        }
    }
}

impl LayoutDirection {
    const fn split_axis(self) -> LayoutAxis {
        match self {
            Self::Left | Self::Right => LayoutAxis::Horizontal,
            Self::Up | Self::Down => LayoutAxis::Vertical,
        }
    }

    const fn inserts_first(self) -> bool {
        matches!(self, Self::Left | Self::Up)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LayoutResizeEdges {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl LayoutResizeEdges {
    pub fn from_pointer(
        pointer: Point<f64, Logical>,
        geometry: Rectangle<i32, Logical>,
        axis: Option<LayoutAxis>,
    ) -> Self {
        let midpoint_x = f64::from(geometry.loc.x) + f64::from(geometry.size.w) / 2.0;
        let midpoint_y = f64::from(geometry.loc.y) + f64::from(geometry.size.h) / 2.0;
        let horizontal = axis != Some(LayoutAxis::Vertical);
        let vertical = axis != Some(LayoutAxis::Horizontal);
        let leading_x = pointer.x < midpoint_x;
        let leading_y = pointer.y < midpoint_y;
        Self {
            top: vertical && leading_y,
            bottom: vertical && !leading_y,
            left: horizontal && leading_x,
            right: horizontal && !leading_x,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutResizeRequest<WindowId> {
    pub window: WindowId,
    pub work_area: Rectangle<i32, Logical>,
    pub gap: i32,
    /// Pointer movement since the preceding sample, in logical pixels.
    pub delta_x: f64,
    pub delta_y: f64,
    pub edges: LayoutResizeEdges,
}

/// A signed change to the focused tile's size, or its layout default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayoutSizeChange {
    Adjust(f64),
    Reset,
    /// The next of [`PRESET_COLUMN_FRACTIONS`] along the layout's main axis.
    NextPreset,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutKeyboardResizeRequest<WindowId> {
    pub window: WindowId,
    pub work_area: Rectangle<i32, Logical>,
    pub gap: i32,
    pub axis: LayoutAxis,
    pub change: LayoutSizeChange,
}

/// A deterministic geometry policy for managed desktop windows.
///
/// Implementations own only their logical arrangement. Window eligibility,
/// floating restore rectangles, protocol configures, output work areas, and
/// lifecycle reconciliation belong to the frontend adapter.
pub trait WindowLayout<WindowId>: Debug
where
    WindowId: Clone + Eq + 'static,
{
    /// Clone the logical layout so interactive previews can be planned without
    /// mutating authoritative compositor state.
    fn snapshot(&self) -> Box<dyn WindowLayout<WindowId>>;

    fn kind(&self) -> WindowLayoutKind;

    /// Stacking leaves geometry under the existing free-placement policy.
    fn manages_geometry(&self) -> bool {
        true
    }

    fn insert(&mut self, insertion: LayoutInsertion<WindowId>);
    fn remove(&mut self, window: &WindowId) -> bool;
    fn contains(&self, window: &WindowId) -> bool;
    fn space_for(&self, window: &WindowId) -> Option<LayoutSpace>;
    fn clear(&mut self);

    /// Transfer one existing leaf without reconstructing any other layout
    /// space. Repeating a move to the current space leaves its position intact.
    fn move_to_space(&mut self, window: &WindowId, destination: LayoutSpace) -> bool {
        let Some(source) = self.space_for(window) else {
            return false;
        };
        if source == destination {
            return false;
        }
        self.insert(LayoutInsertion {
            window: window.clone(),
            space: destination,
            anchor: None,
        });
        true
    }

    /// Update the minimum visual size for one managed leaf. Zero-sized
    /// protocol hints are normalized by the frontend before they arrive here.
    fn update_minimum_size(&mut self, _window: &WindowId, _minimum: Size<i32, Logical>) -> bool {
        false
    }

    /// Supply optional client maximum hints for standalone scrolling geometry.
    /// Zero means unconstrained. Other layouts retain their existing policy.
    fn update_maximum_size(&mut self, _window: &WindowId, _maximum: Size<i32, Logical>) -> bool {
        false
    }

    /// Supply the area used by protocol-aware maximization. Fixed layouts
    /// ignore it; scrolling expands the column to this full padded work area
    /// without removing it from the strip.
    fn set_maximize_area(&mut self, _space: LayoutSpace, _maximize_area: Rectangle<i32, Logical>) {}

    /// The width a new column takes, and a reset column returns to, as a
    /// fraction of the work area. Only the scrolling layout has columns.
    fn set_default_column_fraction(&mut self, _fraction: f64) {}

    /// Toggle true maximize for a managed leaf. Layouts that do not model
    /// expanded leaves keep their existing compositor overlay behavior.
    fn set_maximized(&mut self, _window: &WindowId, _maximized: bool) -> bool {
        false
    }

    fn is_maximized(&self, _window: &WindowId) -> bool {
        false
    }

    /// Reconcile every managed leaf after output or workspace membership
    /// changes. Layouts with additional row state may retain it here.
    fn rebuild(&mut self, insertions: Vec<LayoutInsertion<WindowId>>) {
        self.clear();
        for insertion in insertions {
            self.insert(insertion);
        }
    }

    /// Mark a managed leaf as active. Layouts with a focus-following viewport
    /// can update it here; fixed layouts may keep the default no-op.
    fn activate(&mut self, _window: &WindowId) -> bool {
        false
    }

    /// Exchange two managed leaves while preserving the layout structure.
    /// When requested, independent scrolling tiles carry their strip extent
    /// within the same layout space. Split leaves retain their slot geometry.
    /// Layouts without meaningful positions may keep the default no-op.
    fn swap(&mut self, _first: &WindowId, _second: &WindowId, _preserve_sizes: bool) -> bool {
        false
    }

    /// Move one managed leaf beside another. Fixed tiling layouts may use the
    /// direction to preserve the spatial promise made by a drag preview;
    /// layouts without nested splits keep the default no-op.
    fn move_beside(
        &mut self,
        _window: &WindowId,
        _target: &WindowId,
        _direction: LayoutDirection,
    ) -> bool {
        false
    }

    /// Identify an empty gap between scrolling columns. The returned leaf
    /// identifies the column to insert before (`true`) or after (`false`).
    fn column_insertion_target(
        &self,
        _space: LayoutSpace,
        _window: &WindowId,
        _work_area: Rectangle<i32, Logical>,
        _gap: i32,
        _location: Point<i32, Logical>,
    ) -> Option<(WindowId, bool)> {
        None
    }

    /// Move a leaf into its own scrolling column beside the target's column.
    fn move_to_column(&mut self, _window: &WindowId, _target: &WindowId, _before: bool) -> bool {
        false
    }

    /// Plan an interactive edge drop while keeping the hovered region stable.
    /// Fixed layouts use their normal mutation. Viewport layouts may retain a
    /// temporary, unconstrained view so removing the dragged leaf does not move
    /// the target out from under the pointer before the drop is committed.
    fn move_beside_for_preview(
        &mut self,
        window: &WindowId,
        target: &WindowId,
        direction: LayoutDirection,
        _work_area: Rectangle<i32, Logical>,
        _gap: i32,
        _axis: LayoutAxis,
    ) -> bool {
        self.move_beside(window, target, direction)
    }

    /// Adjust layout-owned geometry for an interactive resize. The request is
    /// deliberately expressed without compositor or protocol types so a new
    /// layout can implement its own size policy without touching input code.
    fn resize(&mut self, _request: LayoutResizeRequest<WindowId>) -> bool {
        false
    }

    /// Resize the focused leaf in size coordinates, independent of which side
    /// of its shared boundary it occupies. Layouts select the nearest split.
    fn resize_from_keyboard(&mut self, _request: LayoutKeyboardResizeRequest<WindowId>) -> bool {
        false
    }

    /// Resolve stateful viewport placement before an output is arranged.
    /// Fixed layouts keep the default no-op.
    fn prepare_arrange(
        &mut self,
        _space: LayoutSpace,
        _work_area: Rectangle<i32, Logical>,
        _gap: i32,
        _axis: LayoutAxis,
    ) {
    }

    /// Translate a layout-owned horizontal viewport by one gesture delta.
    /// Fixed layouts keep the default no-op.
    fn scroll_horizontally(
        &mut self,
        _space: LayoutSpace,
        _work_area: Rectangle<i32, Logical>,
        _gap: i32,
        _axis: LayoutAxis,
        _delta_x: f64,
    ) -> bool {
        false
    }

    /// Settle a translated viewport, optionally cancelling back to its
    /// original active leaf. The returned leaf should receive keyboard focus.
    fn finish_horizontal_scroll(
        &mut self,
        _space: LayoutSpace,
        _work_area: Rectangle<i32, Logical>,
        _gap: i32,
        _axis: LayoutAxis,
        _cancelled: bool,
        _projected_translation: Option<f64>,
    ) -> Option<WindowId> {
        None
    }

    /// Arrange one output. `gap` is the logical distance between siblings;
    /// outer insets are already reflected in `work_area`.
    fn arrange(
        &self,
        space: LayoutSpace,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
    ) -> Vec<LayoutPlacement<WindowId>>;
}

/// Selects the visually nearest leaf in one cardinal direction. Keeping this
/// policy independent from the layout tree makes focus and keyboard swaps work
/// consistently for Dwindle, columns, master/stack, and future algorithms.
pub fn directional_neighbor<WindowId>(
    focused: &WindowId,
    placements: &[LayoutPlacement<WindowId>],
    direction: LayoutDirection,
) -> Option<WindowId>
where
    WindowId: Clone + Eq,
{
    let current = placements
        .iter()
        .find(|placement| &placement.window == focused)?
        .geometry;
    let current_center = rectangle_center(current);

    placements
        .iter()
        .filter(|placement| &placement.window != focused)
        .filter_map(|placement| {
            let candidate = placement.geometry;
            let center = rectangle_center(candidate);
            let in_direction = match direction {
                LayoutDirection::Left => center.0 < current_center.0,
                LayoutDirection::Right => center.0 > current_center.0,
                LayoutDirection::Up => center.1 < current_center.1,
                LayoutDirection::Down => center.1 > current_center.1,
            };
            if !in_direction {
                return None;
            }

            let horizontal = matches!(direction, LayoutDirection::Left | LayoutDirection::Right);
            let aligned = if horizontal {
                ranges_overlap(
                    current.loc.y,
                    current.loc.y.saturating_add(current.size.h),
                    candidate.loc.y,
                    candidate.loc.y.saturating_add(candidate.size.h),
                )
            } else {
                ranges_overlap(
                    current.loc.x,
                    current.loc.x.saturating_add(current.size.w),
                    candidate.loc.x,
                    candidate.loc.x.saturating_add(candidate.size.w),
                )
            };
            let primary = if horizontal {
                (center.0 - current_center.0).abs()
            } else {
                (center.1 - current_center.1).abs()
            };
            let perpendicular = if horizontal {
                (center.1 - current_center.1).abs()
            } else {
                (center.0 - current_center.0).abs()
            };
            Some((placement, (!aligned, primary, perpendicular)))
        })
        .min_by(|(_, left), (_, right)| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.total_cmp(&right.1))
                .then_with(|| left.2.total_cmp(&right.2))
        })
        .map(|(placement, _)| placement.window.clone())
}

fn rectangle_center(rectangle: Rectangle<i32, Logical>) -> (f64, f64) {
    (
        f64::from(rectangle.loc.x) + f64::from(rectangle.size.w) / 2.0,
        f64::from(rectangle.loc.y) + f64::from(rectangle.size.h) / 2.0,
    )
}

fn ranges_overlap(first_start: i32, first_end: i32, second_start: i32, second_end: i32) -> bool {
    first_start < second_end && second_start < first_end
}

pub fn create_window_layout<WindowId>(
    kind: WindowLayoutKind,
) -> Box<dyn WindowLayout<WindowId>>
where
    WindowId: Clone + Debug + Eq + 'static,
{
    match kind {
        WindowLayoutKind::Stacking => Box::<StackingLayout>::default(),
        WindowLayoutKind::Dwindle => Box::<DwindleLayout<WindowId>>::default(),
        WindowLayoutKind::Scrolling => Box::<ScrollingLayout<WindowId>>::default(),
    }
}

fn layout_minimum_size<WindowId>(
    minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    window: &WindowId,
) -> Size<i32, Logical>
where
    WindowId: Eq,
{
    minimum_sizes
        .iter()
        .find_map(|(candidate, minimum)| (candidate == window).then_some(*minimum))
        .unwrap_or_else(|| Size::from((1, 1)))
}

fn update_layout_minimum_size<WindowId>(
    minimum_sizes: &mut Vec<(WindowId, Size<i32, Logical>)>,
    window: &WindowId,
    minimum: Size<i32, Logical>,
) -> bool
where
    WindowId: Clone + Eq,
{
    let minimum = Size::from((minimum.w.max(1), minimum.h.max(1)));
    if let Some((_, current)) = minimum_sizes
        .iter_mut()
        .find(|(candidate, _)| candidate == window)
    {
        if *current == minimum {
            return false;
        }
        *current = minimum;
        return true;
    }
    minimum_sizes.push((window.clone(), minimum));
    true
}

fn remove_layout_minimum_size<WindowId>(
    minimum_sizes: &mut Vec<(WindowId, Size<i32, Logical>)>,
    window: &WindowId,
) where
    WindowId: Eq,
{
    minimum_sizes.retain(|(candidate, _)| candidate != window);
}

#[derive(Clone, Debug, Default)]
struct StackingLayout;

impl<WindowId> WindowLayout<WindowId> for StackingLayout
where
    WindowId: Clone + Eq + 'static,
{
    fn snapshot(&self) -> Box<dyn WindowLayout<WindowId>> {
        Box::new(self.clone())
    }

    fn kind(&self) -> WindowLayoutKind {
        WindowLayoutKind::Stacking
    }

    fn manages_geometry(&self) -> bool {
        false
    }

    fn insert(&mut self, _insertion: LayoutInsertion<WindowId>) {}

    fn remove(&mut self, _window: &WindowId) -> bool {
        false
    }

    fn contains(&self, _window: &WindowId) -> bool {
        false
    }

    fn space_for(&self, _window: &WindowId) -> Option<LayoutSpace> {
        None
    }

    fn clear(&mut self) {}

    fn arrange(
        &self,
        _space: LayoutSpace,
        _work_area: Rectangle<i32, Logical>,
        _gap: i32,
    ) -> Vec<LayoutPlacement<WindowId>> {
        Vec::new()
    }
}

/// Hyprland-inspired dynamic binary-space-partitioning layout.
///
/// Each new window splits the focused leaf on its output (or the most recently
/// inserted leaf when focus is elsewhere). Like Hyprland's default dwindle
/// policy, split direction is derived from the current parent aspect ratio, so
/// output rotation and resizing naturally recompute ordinary splits. A
/// directional edge drop pins only its new split to the direction promised by
/// the preview. Removal collapses the now-single-child parent.
#[derive(Clone, Debug)]
struct DwindleLayout<WindowId> {
    roots: HashMap<LayoutSpace, DwindleNode<WindowId>>,
    minimum_sizes: Vec<(WindowId, Size<i32, Logical>)>,
}

impl<WindowId> Default for DwindleLayout<WindowId> {
    fn default() -> Self {
        Self {
            roots: HashMap::new(),
            minimum_sizes: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
enum DwindleNode<WindowId> {
    Window(WindowId),
    Split {
        /// Interactive edge drops pin the requested axis. Ordinary dwindle
        /// insertion remains adaptive and derives its axis from the parent.
        axis: Option<LayoutAxis>,
        ratio: f64,
        first: Box<Self>,
        second: Box<Self>,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ResizedAxes {
    horizontal: bool,
    vertical: bool,
    changed: bool,
}

#[derive(Clone, Copy)]
struct DwindleMinimumEntry {
    geometry_size: Size<i32, Logical>,
    has_auto_axis: bool,
    minimum: Size<i32, Logical>,
    first_child: usize,
    second_child: usize,
}

impl<WindowId> DwindleNode<WindowId>
where
    WindowId: Clone + Eq,
{
    fn contains(&self, window: &WindowId) -> bool {
        match self {
            Self::Window(candidate) => candidate == window,
            Self::Split { first, second, .. } => first.contains(window) || second.contains(window),
        }
    }

    fn first_window(&self) -> &WindowId {
        match self {
            Self::Window(window) => window,
            Self::Split { first, .. } => first.first_window(),
        }
    }

    fn last_window(&self) -> &WindowId {
        match self {
            Self::Window(window) => window,
            Self::Split { second, .. } => second.last_window(),
        }
    }

    fn window_ids(&self) -> Vec<WindowId> {
        match self {
            Self::Window(window) => vec![window.clone()],
            Self::Split { first, second, .. } => {
                let mut windows = first.window_ids();
                windows.extend(second.window_ids());
                windows
            }
        }
    }

    fn leaf_count(&self) -> usize {
        match self {
            Self::Window(_) => 1,
            Self::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }

    fn retained(self, keep: &impl Fn(&WindowId) -> bool) -> Option<Self> {
        match self {
            Self::Window(window) => keep(&window).then_some(Self::Window(window)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => match (first.retained(keep), second.retained(keep)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(child), None) | (None, Some(child)) => Some(child),
                (None, None) => None,
            },
        }
    }

    fn split_window(&mut self, anchor: &WindowId, window: WindowId) -> bool {
        match self {
            Self::Window(candidate) if candidate == anchor => {
                let previous = candidate.clone();
                *self = Self::Split {
                    axis: None,
                    ratio: 0.5,
                    first: Box::new(Self::Window(previous)),
                    second: Box::new(Self::Window(window)),
                };
                true
            }
            Self::Window(_) => false,
            Self::Split { first, second, .. } => {
                first.split_window(anchor, window.clone()) || second.split_window(anchor, window)
            }
        }
    }

    fn split_window_adaptive(
        &mut self,
        anchor: &WindowId,
        window: WindowId,
        inserts_first: bool,
    ) -> bool {
        match self {
            Self::Window(candidate) if candidate == anchor => {
                let previous = candidate.clone();
                let (first, second) = if inserts_first {
                    (Self::Window(window), Self::Window(previous))
                } else {
                    (Self::Window(previous), Self::Window(window))
                };
                *self = Self::Split {
                    axis: None,
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                };
                true
            }
            Self::Window(_) => false,
            Self::Split { first, second, .. } => {
                first.split_window_adaptive(anchor, window.clone(), inserts_first)
                    || second.split_window_adaptive(anchor, window, inserts_first)
            }
        }
    }

    fn set_divider_ratio(&mut self, path: u64, next_ratio: f64) -> bool {
        let depth = (path & 0x3f) as usize;
        if depth > 58 {
            return false;
        }
        let bits = path >> 6;
        let mut cursor = self;
        for step in 0..depth {
            let Self::Split { first, second, .. } = cursor else {
                return false;
            };
            cursor = if ((bits >> step) & 1) == 0 {
                first.as_mut()
            } else {
                second.as_mut()
            };
        }
        let Self::Split { ratio, .. } = cursor else {
            return false;
        };
        if (*ratio - next_ratio).abs() <= f64::EPSILON {
            return false;
        }
        *ratio = next_ratio;
        true
    }

    fn split_window_beside(
        &mut self,
        anchor: &WindowId,
        window: WindowId,
        direction: LayoutDirection,
    ) -> bool {
        match self {
            Self::Window(candidate) if candidate == anchor => {
                let previous = candidate.clone();
                let (first, second) = if direction.inserts_first() {
                    (Self::Window(window), Self::Window(previous))
                } else {
                    (Self::Window(previous), Self::Window(window))
                };
                *self = Self::Split {
                    axis: Some(direction.split_axis()),
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                };
                true
            }
            Self::Window(_) => false,
            Self::Split { first, second, .. } => {
                first.split_window_beside(anchor, window.clone(), direction)
                    || second.split_window_beside(anchor, window, direction)
            }
        }
    }

    fn remove(self, window: &WindowId) -> (Option<Self>, bool) {
        match self {
            Self::Window(candidate) => {
                if &candidate == window {
                    (None, true)
                } else {
                    (Some(Self::Window(candidate)), false)
                }
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let (first, removed) = first.remove(window);
                if removed {
                    return match first {
                        Some(first) => (
                            Some(Self::Split {
                                axis,
                                ratio,
                                first: Box::new(first),
                                second,
                            }),
                            true,
                        ),
                        None => (Some(*second), true),
                    };
                }
                let (second, removed) = second.remove(window);
                if !removed {
                    return (
                        Some(Self::Split {
                            axis,
                            ratio,
                            first: Box::new(first.expect("unchanged first dwindle child")),
                            second: Box::new(second.expect("unchanged second dwindle child")),
                        }),
                        false,
                    );
                }
                match second {
                    Some(second) => (
                        Some(Self::Split {
                            axis,
                            ratio,
                            first: Box::new(first.expect("retained first dwindle child")),
                            second: Box::new(second),
                        }),
                        true,
                    ),
                    None => (first, true),
                }
            }
        }
    }

    fn minimum_size(
        &self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> Size<i32, Logical> {
        match self {
            Self::Window(window) => layout_minimum_size(minimum_sizes, window),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let axis = resolved_split_axis(*axis, geometry);
                let (first_geometry, second_geometry) =
                    split_geometry_on_axis(geometry, gap, *ratio, axis);
                let first_minimum = first.minimum_size(first_geometry, gap, minimum_sizes);
                let second_minimum = second.minimum_size(second_geometry, gap, minimum_sizes);
                match axis {
                    LayoutAxis::Horizontal => Size::from((
                        first_minimum
                            .w
                            .saturating_add(gap.max(0))
                            .saturating_add(second_minimum.w),
                        first_minimum.h.max(second_minimum.h),
                    )),
                    LayoutAxis::Vertical => Size::from((
                        first_minimum.w.max(second_minimum.w),
                        first_minimum
                            .h
                            .saturating_add(gap.max(0))
                            .saturating_add(second_minimum.h),
                    )),
                }
            }
        }
    }

    fn cache_minimum_sizes(
        &self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        cache: &mut Vec<DwindleMinimumEntry>,
    ) -> usize {
        match self {
            Self::Window(window) => {
                let minimum = layout_minimum_size(minimum_sizes, window);
                let index = cache.len();
                cache.push(DwindleMinimumEntry {
                    geometry_size: geometry.size,
                    has_auto_axis: false,
                    minimum,
                    first_child: 0,
                    second_child: 0,
                });
                index
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let resolved = resolved_split_axis(*axis, geometry);
                let (first_geometry, second_geometry) =
                    split_geometry_on_axis(geometry, gap, *ratio, resolved);
                let first_child =
                    first.cache_minimum_sizes(first_geometry, gap, minimum_sizes, cache);
                let second_child =
                    second.cache_minimum_sizes(second_geometry, gap, minimum_sizes, cache);
                let first_entry = cache[first_child];
                let second_entry = cache[second_child];
                let minimum = match resolved {
                    LayoutAxis::Horizontal => Size::from((
                        first_entry
                            .minimum
                            .w
                            .saturating_add(gap.max(0))
                            .saturating_add(second_entry.minimum.w),
                        first_entry.minimum.h.max(second_entry.minimum.h),
                    )),
                    LayoutAxis::Vertical => Size::from((
                        first_entry.minimum.w.max(second_entry.minimum.w),
                        first_entry
                            .minimum
                            .h
                            .saturating_add(gap.max(0))
                            .saturating_add(second_entry.minimum.h),
                    )),
                };
                let has_auto_axis =
                    axis.is_none() || first_entry.has_auto_axis || second_entry.has_auto_axis;
                let index = cache.len();
                cache.push(DwindleMinimumEntry {
                    geometry_size: geometry.size,
                    has_auto_axis,
                    minimum,
                    first_child,
                    second_child,
                });
                index
            }
        }
    }

    fn arrange(
        &self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        placements: &mut Vec<LayoutPlacement<WindowId>>,
    ) {
        self.arrange_inner(geometry, gap, minimum_sizes, placements, None);
    }

    fn arrange_with_dividers(
        &self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        placements: &mut Vec<LayoutPlacement<WindowId>>,
        dividers: &mut Vec<LayoutDivider<WindowId>>,
    ) {
        self.arrange_inner(geometry, gap, minimum_sizes, placements, Some(dividers));
    }

    fn arrange_inner(
        &self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        placements: &mut Vec<LayoutPlacement<WindowId>>,
        dividers: Option<&mut Vec<LayoutDivider<WindowId>>>,
    ) {
        if let Self::Window(window) = self {
            placements.push(LayoutPlacement {
                window: window.clone(),
                geometry,
            });
            return;
        }
        let mut cache = Vec::new();
        let root = self.cache_minimum_sizes(geometry, gap, minimum_sizes, &mut cache);
        self.arrange_cached(
            geometry,
            gap,
            minimum_sizes,
            &mut cache,
            root,
            0,
            0,
            placements,
            dividers,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn arrange_cached(
        &self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        cache: &mut Vec<DwindleMinimumEntry>,
        mut node_index: usize,
        depth: usize,
        bits: u64,
        placements: &mut Vec<LayoutPlacement<WindowId>>,
        mut dividers: Option<&mut Vec<LayoutDivider<WindowId>>>,
    ) {
        match self {
            Self::Window(window) => placements.push(LayoutPlacement {
                window: window.clone(),
                geometry,
            }),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let mut entry = cache[node_index];
                if entry.has_auto_axis && entry.geometry_size != geometry.size {
                    node_index = self.cache_minimum_sizes(geometry, gap, minimum_sizes, cache);
                    entry = cache[node_index];
                }
                let first_minimum = cache[entry.first_child].minimum;
                let second_minimum = cache[entry.second_child].minimum;
                let resolved = resolved_split_axis(*axis, geometry);
                let (first_geometry, second_geometry) = split_geometry_on_axis_with_minimums(
                    geometry,
                    gap,
                    *ratio,
                    first_minimum,
                    second_minimum,
                    resolved,
                );
                if let Some(dividers) = dividers.as_deref_mut()
                    && depth <= 58
                {
                    let divider_rect = match resolved {
                        LayoutAxis::Horizontal => {
                            let x = first_geometry.loc.x.saturating_add(first_geometry.size.w);
                            let w = second_geometry.loc.x.saturating_sub(x).max(0);
                            Rectangle::new(
                                Point::from((x, geometry.loc.y)),
                                Size::from((w, geometry.size.h)),
                            )
                        }
                        LayoutAxis::Vertical => {
                            let y = first_geometry.loc.y.saturating_add(first_geometry.size.h);
                            let h = second_geometry.loc.y.saturating_sub(y).max(0);
                            Rectangle::new(
                                Point::from((geometry.loc.x, y)),
                                Size::from((geometry.size.w, h)),
                            )
                        }
                    };
                    let total_extent =
                        resolved.main_extent(first_geometry) + resolved.main_extent(second_geometry);
                    let effective_ratio = if total_extent > 0 {
                        (f64::from(resolved.main_extent(first_geometry)) / f64::from(total_extent))
                            .clamp(0.1, 0.9)
                    } else {
                        *ratio
                    };
                    dividers.push(LayoutDivider {
                        path: (bits << 6) | (depth as u64),
                        axis: resolved,
                        ratio: effective_ratio,
                        geometry: divider_rect,
                        bounds: geometry,
                        first_window: first.last_window().clone(),
                        second_window: second.first_window().clone(),
                    });
                }
                first.arrange_cached(
                    first_geometry,
                    gap,
                    minimum_sizes,
                    cache,
                    entry.first_child,
                    depth + 1,
                    bits,
                    placements,
                    dividers.as_deref_mut(),
                );
                second.arrange_cached(
                    second_geometry,
                    gap,
                    minimum_sizes,
                    cache,
                    entry.second_child,
                    depth + 1,
                    bits | (1_u64 << depth),
                    placements,
                    dividers,
                );
            }
        }
    }

    fn resize_window(
        &mut self,
        window: &WindowId,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        edges: LayoutResizeEdges,
        delta_x: f64,
        delta_y: f64,
    ) -> ResizedAxes {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return ResizedAxes::default();
        };
        let window_in_first = first.contains(window);
        let window_in_second = !window_in_first && second.contains(window);
        if !window_in_first && !window_in_second {
            return ResizedAxes::default();
        }

        let axis = resolved_split_axis(*axis, geometry);
        let (first_geometry, second_geometry) = split_geometry_on_axis(geometry, gap, *ratio, axis);
        let mut resized = if window_in_first {
            first.resize_window(window, first_geometry, gap, edges, delta_x, delta_y)
        } else {
            second.resize_window(window, second_geometry, gap, edges, delta_x, delta_y)
        };

        let horizontal_split = axis == LayoutAxis::Horizontal;
        let handles_boundary = if horizontal_split {
            !resized.horizontal
                && ((window_in_first && edges.right) || (window_in_second && edges.left))
        } else {
            !resized.vertical
                && ((window_in_first && edges.bottom) || (window_in_second && edges.top))
        };
        if !handles_boundary {
            return resized;
        }

        let extent = if horizontal_split {
            geometry.size.w
        } else {
            geometry.size.h
        };
        let available = extent.saturating_sub(gap.max(0)).max(2);
        let delta = if horizontal_split { delta_x } else { delta_y };
        if delta.is_finite() && delta != 0.0 {
            let next = (*ratio + delta / f64::from(available)).clamp(0.1, 0.9);
            if (next - *ratio).abs() > f64::EPSILON {
                *ratio = next;
                resized.changed = true;
            }
        }
        if horizontal_split {
            resized.horizontal = true;
        } else {
            resized.vertical = true;
        }
        resized
    }

    /// Keep a manually resized tree in its current orientation. Re-evaluating
    /// adaptive axes after moving a boundary can turn "grow width" into a
    /// narrower window when a child rectangle crosses a square aspect ratio.
    fn retain_split_axes(
        &mut self,
        geometry: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return;
        };
        let resolved = resolved_split_axis(*axis, geometry);
        let (raw_first, raw_second) = split_geometry_on_axis(geometry, gap, *ratio, resolved);
        let (first_geometry, second_geometry) = split_geometry_on_axis_with_minimums(
            geometry,
            gap,
            *ratio,
            first.minimum_size(raw_first, gap, minimum_sizes),
            second.minimum_size(raw_second, gap, minimum_sizes),
            resolved,
        );
        *axis = Some(resolved);
        first.retain_split_axes(first_geometry, gap, minimum_sizes);
        second.retain_split_axes(second_geometry, gap, minimum_sizes);
    }

    /// `Some(false)` means the nearest matching split is at its limit. Do not
    /// fall through to an outer split or the scrolling column in that case.
    fn resize_from_keyboard(
        &mut self,
        request: &LayoutKeyboardResizeRequest<WindowId>,
        geometry: Rectangle<i32, Logical>,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> Option<bool> {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return None;
        };
        let in_first = first.contains(&request.window);
        if !in_first && !second.contains(&request.window) {
            return None;
        }
        let axis = resolved_split_axis(*axis, geometry);
        let gap = request.gap.max(0);
        let (raw_first, raw_second) = split_geometry_on_axis(geometry, gap, *ratio, axis);
        let first_min = first.minimum_size(raw_first, gap, minimum_sizes);
        let second_min = second.minimum_size(raw_second, gap, minimum_sizes);
        let (first_geometry, second_geometry) = split_geometry_on_axis_with_minimums(
            geometry, gap, *ratio, first_min, second_min, axis,
        );
        let child_result = if in_first {
            first.resize_from_keyboard(request, first_geometry, minimum_sizes)
        } else {
            second.resize_from_keyboard(request, second_geometry, minimum_sizes)
        };
        if child_result.is_some() || axis != request.axis {
            return child_result;
        }
        let extent = axis.main_extent(geometry).max(2);
        let available = extent - gap.clamp(0, extent - 2);
        let next = match request.change {
            LayoutSizeChange::Adjust(delta) if delta.is_finite() && delta != 0.0 => {
                let signed_delta = if in_first { delta } else { -delta };
                ((f64::from(axis.main_extent(first_geometry)) + signed_delta)
                    / f64::from(available))
                .clamp(0.1, 0.9)
            }
            LayoutSizeChange::Adjust(_) | LayoutSizeChange::NextPreset => return Some(false),
            LayoutSizeChange::Reset => 0.5,
        };
        let next_geometry =
            split_geometry_on_axis_with_minimums(geometry, gap, next, first_min, second_min, axis);
        if matches!(request.change, LayoutSizeChange::Adjust(_))
            && next_geometry == (first_geometry, second_geometry)
        {
            return Some(false);
        }
        let changed = (*ratio - next).abs() > f64::EPSILON;
        *ratio = next;
        Some(changed)
    }

    fn swap_windows(&mut self, first: &WindowId, second: &WindowId) {
        match self {
            Self::Window(window) if window == first => *window = second.clone(),
            Self::Window(window) if window == second => *window = first.clone(),
            Self::Window(_) => {}
            Self::Split {
                first: first_child,
                second: second_child,
                ..
            } => {
                first_child.swap_windows(first, second);
                second_child.swap_windows(first, second);
            }
        }
    }
}

impl<WindowId> WindowLayout<WindowId> for DwindleLayout<WindowId>
where
    WindowId: Clone + Debug + Eq + 'static,
{
    fn snapshot(&self) -> Box<dyn WindowLayout<WindowId>> {
        Box::new(self.clone())
    }

    fn kind(&self) -> WindowLayoutKind {
        WindowLayoutKind::Dwindle
    }

    fn insert(&mut self, insertion: LayoutInsertion<WindowId>) {
        self.remove(&insertion.window);
        let Some(root) = self.roots.get_mut(&insertion.space) else {
            self.roots
                .insert(insertion.space, DwindleNode::Window(insertion.window));
            return;
        };
        let anchor = insertion
            .anchor
            .filter(|anchor| root.contains(anchor))
            .unwrap_or_else(|| root.last_window().clone());
        let inserted = root.split_window(&anchor, insertion.window);
        debug_assert!(inserted, "dwindle insertion anchor must exist");
    }

    fn remove(&mut self, window: &WindowId) -> bool {
        let space = self
            .roots
            .iter()
            .find_map(|(space, root)| root.contains(window).then_some(*space));
        let Some(space) = space else {
            return false;
        };
        let root = self
            .roots
            .remove(&space)
            .expect("located dwindle layout space must exist");
        let (root, removed) = root.remove(window);
        if let Some(root) = root {
            self.roots.insert(space, root);
        }
        remove_layout_minimum_size(&mut self.minimum_sizes, window);
        removed
    }

    fn contains(&self, window: &WindowId) -> bool {
        self.roots.values().any(|root| root.contains(window))
    }

    fn space_for(&self, window: &WindowId) -> Option<LayoutSpace> {
        self.roots
            .iter()
            .find_map(|(space, root)| root.contains(window).then_some(*space))
    }

    fn clear(&mut self) {
        self.roots.clear();
        self.minimum_sizes.clear();
    }

    fn update_minimum_size(&mut self, window: &WindowId, minimum: Size<i32, Logical>) -> bool {
        self.contains(window)
            && update_layout_minimum_size(&mut self.minimum_sizes, window, minimum)
    }

    fn swap(&mut self, first: &WindowId, second: &WindowId, _preserve_sizes: bool) -> bool {
        if first == second || !self.contains(first) || !self.contains(second) {
            return false;
        }
        for root in self.roots.values_mut() {
            root.swap_windows(first, second);
        }
        true
    }

    fn move_beside(
        &mut self,
        window: &WindowId,
        target: &WindowId,
        direction: LayoutDirection,
    ) -> bool {
        if window == target || !self.contains(window) || !self.contains(target) {
            return false;
        }
        let source_space = self
            .space_for(window)
            .expect("located dwindle source must have a layout space");
        let destination_space = self
            .space_for(target)
            .expect("located dwindle target must have a layout space");
        let retained_minimum = self
            .minimum_sizes
            .iter()
            .find_map(|(candidate, minimum)| (candidate == window).then_some(*minimum));
        let moved = window.clone();
        let removed = self.remove(window);
        debug_assert!(removed, "validated dwindle source must be removable");

        let inserted = self
            .roots
            .get_mut(&destination_space)
            .is_some_and(|root| root.split_window_beside(target, moved.clone(), direction));
        if !inserted {
            // Keep the operation transactional even if a future tree mutation
            // invalidates the target between validation and insertion.
            self.insert(LayoutInsertion {
                window: moved,
                space: source_space,
                anchor: None,
            });
            if let Some(minimum) = retained_minimum {
                update_layout_minimum_size(&mut self.minimum_sizes, window, minimum);
            }
            return false;
        }
        if let Some(minimum) = retained_minimum {
            update_layout_minimum_size(&mut self.minimum_sizes, window, minimum);
        }
        true
    }

    fn resize_from_keyboard(&mut self, request: LayoutKeyboardResizeRequest<WindowId>) -> bool {
        let Some(root) = self
            .roots
            .values_mut()
            .find(|root| root.contains(&request.window))
        else {
            return false;
        };
        // Commit the orientation choice only if a size actually changes.
        let mut resized = root.clone();
        resized.retain_split_axes(request.work_area, request.gap.max(0), &self.minimum_sizes);
        if !resized
            .resize_from_keyboard(&request, request.work_area, &self.minimum_sizes)
            .unwrap_or(false)
        {
            return false;
        }
        *root = resized;
        true
    }

    fn resize(&mut self, request: LayoutResizeRequest<WindowId>) -> bool {
        if !request.delta_x.is_finite() || !request.delta_y.is_finite() {
            return false;
        }
        let Some(root) = self
            .roots
            .values_mut()
            .find(|root| root.contains(&request.window))
        else {
            return false;
        };
        root.resize_window(
            &request.window,
            request.work_area,
            request.gap.max(0),
            request.edges,
            request.delta_x,
            request.delta_y,
        )
        .changed
    }

    fn arrange(
        &self,
        space: LayoutSpace,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
    ) -> Vec<LayoutPlacement<WindowId>> {
        let Some(root) = self.roots.get(&space) else {
            return Vec::new();
        };
        let mut placements = Vec::new();
        root.arrange(work_area, gap.max(0), &self.minimum_sizes, &mut placements);
        placements
    }
}

/// A focus-following strip of tiles along the output's natural scrolling axis.
///
/// The layout borrows niri's infinite strip of columns, but gives it a
/// Denial-specific rhythm: every new column starts at three fifths of the work
/// area and owns a directional split tree. Drops stack tiles across the strip;
/// gaps between columns accept independent columns. A lone column is centered;
/// after that the viewport moves only far
/// enough to reveal the active column and retains as many neighbors as fit.
/// Quarter-turned outputs rotate the strip while tile splits remain physical.
#[derive(Clone, Debug)]
struct ScrollingLayout<WindowId> {
    maximum_sizes: Vec<(WindowId, Size<i32, Logical>)>,
    rows: HashMap<LayoutSpace, ScrollingRow<WindowId>>,
    minimum_sizes: Vec<(WindowId, Size<i32, Logical>)>,
    default_column_fraction: f64,
}

impl<WindowId> Default for ScrollingLayout<WindowId> {
    fn default() -> Self {
        Self {
            rows: HashMap::new(),
            maximum_sizes: Vec::new(),
            minimum_sizes: Vec::new(),
            default_column_fraction: DEFAULT_SCROLLING_COLUMN_FRACTION,
        }
    }
}

#[derive(Clone, Debug)]
struct ScrollingRow<WindowId> {
    columns: Vec<ScrollingColumn<WindowId>>,
    active: Option<WindowId>,
    axis: LayoutAxis,
    viewport_extent: i32,
    viewport_gap: i32,
    view_start: Option<f64>,
    maximize_area: Option<Rectangle<i32, Logical>>,
    view_to_restore: Option<ScrollingViewSnapshot>,
    scroll_origin: Option<f64>,
    needs_reveal: bool,
    preview_view_locked: bool,
    resize_view_anchored: bool,
}

#[derive(Clone, Debug)]
struct ScrollingColumn<WindowId> {
    /// Manual lone-tile cross-axis size in logical pixels. None is automatic/full.
    /// Grouping clears this; maximize only temporarily overrides it.
    cross_extent: Option<i32>,
    root: DwindleNode<WindowId>,
    active: WindowId,
    width_fraction: f64,
    maximized: bool,
}

#[derive(Debug)]
struct ExtractedScrollingLeaf<WindowId> {
    window: WindowId,
    column_width_fraction: f64,
    cross_extent: Option<i32>,
    maximized: bool,
}

#[derive(Clone, Copy, Debug)]
struct ScrollingViewSnapshot {
    axis: LayoutAxis,
    viewport_extent: i32,
    viewport_gap: i32,
    view_start: Option<f64>,
}

pub const DEFAULT_SCROLLING_COLUMN_FRACTION: f64 = 3.0 / 5.0;

/// The widths `cyclePresetWindowWidth` steps through, as fractions of the
/// work area, narrowest first.
pub const PRESET_COLUMN_FRACTIONS: [f64; 3] = [1.0 / 3.0, 1.0 / 2.0, 2.0 / 3.0];

/// The preset after an `extent` out of `work_extent` pixels: the narrowest
/// one more than a pixel wider, or else the narrowest of all. A width the
/// user set between two presets steps up to the next.
pub fn next_preset_fraction(extent: i32, work_extent: i32) -> f64 {
    let work = f64::from(work_extent.max(1));
    PRESET_COLUMN_FRACTIONS
        .into_iter()
        .find(|fraction| (work * fraction).round() > f64::from(extent) + 1.0)
        .unwrap_or(PRESET_COLUMN_FRACTIONS[0])
}
pub const MIN_SCROLLING_COLUMN_FRACTION: f64 = 1.0 / 4.0;

impl<WindowId> ScrollingColumn<WindowId>
where
    WindowId: Clone + Eq,
{
    fn single(window: WindowId, width_fraction: f64) -> Self {
        Self {
            cross_extent: None,
            root: DwindleNode::Window(window.clone()),
            active: window,
            width_fraction,
            maximized: false,
        }
    }

    fn contains(&self, window: &WindowId) -> bool {
        self.root.contains(window)
    }

    fn split_window_beside(
        &mut self,
        target: &WindowId,
        window: WindowId,
        direction: LayoutDirection,
    ) -> bool {
        let inserted = self.root.split_window_beside(target, window, direction);
        if inserted {
            self.cross_extent = None;
        }
        inserted
    }

    fn cross_axis(axis: LayoutAxis) -> LayoutAxis {
        match axis {
            LayoutAxis::Horizontal => LayoutAxis::Vertical,
            LayoutAxis::Vertical => LayoutAxis::Horizontal,
        }
    }

    fn bounded_cross_extent(
        &self,
        geometry: Rectangle<i32, Logical>,
        axis: LayoutAxis,
        requested: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        maximum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> i32 {
        let cross = Self::cross_axis(axis);
        let minimum = cross
            .main_size(layout_minimum_size(minimum_sizes, &self.active))
            .max(1);
        let maximum = maximum_sizes
            .iter()
            .find(|(window, _)| window == &self.active)
            .map_or(0, |(_, size)| cross.main_size(*size));
        let available = cross.main_extent(geometry).max(1);
        let upper = if maximum > 0 {
            available.min(maximum)
        } else {
            available
        };
        requested.clamp(minimum, upper.max(minimum))
    }

    /// The same rectangle feeds arrangement and both resize paths. Never apply
    /// lone sizing to a split tree: its shared boundaries still fill the column.
    fn geometry(
        &self,
        geometry: Rectangle<i32, Logical>,
        axis: LayoutAxis,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        maximum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> Rectangle<i32, Logical> {
        if self.maximized || self.root.leaf_count() != 1 {
            return geometry;
        }
        let cross = Self::cross_axis(axis);
        let extent = self.bounded_cross_extent(
            geometry,
            axis,
            self.cross_extent
                .unwrap_or_else(|| cross.main_extent(geometry)),
            minimum_sizes,
            maximum_sizes,
        );
        let mut geometry = geometry;
        match cross {
            LayoutAxis::Horizontal => geometry.size.w = extent,
            LayoutAxis::Vertical => geometry.size.h = extent,
        }
        geometry
    }

    fn resize_cross_axis(
        &mut self,
        change: LayoutSizeChange,
        geometry: Rectangle<i32, Logical>,
        axis: LayoutAxis,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        maximum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> bool {
        let next = match change {
            LayoutSizeChange::NextPreset => return false,
            LayoutSizeChange::Reset => None,
            LayoutSizeChange::Adjust(delta) if delta.is_finite() && delta != 0.0 => {
                let current = Self::cross_axis(axis).main_extent(self.geometry(
                    geometry,
                    axis,
                    minimum_sizes,
                    maximum_sizes,
                ));
                let requested = (f64::from(current) + delta)
                    .round()
                    .clamp(1.0, f64::from(i32::MAX)) as i32;
                let next = self.bounded_cross_extent(
                    geometry,
                    axis,
                    requested,
                    minimum_sizes,
                    maximum_sizes,
                );
                if next == current {
                    return false;
                }
                Some(next)
            }
            LayoutSizeChange::Adjust(_) => return false,
        };
        let changed = self.cross_extent != next;
        self.cross_extent = next;
        changed
    }

    fn main_minimum(
        &self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        axis: LayoutAxis,
        requested_extent: i32,
    ) -> i32 {
        let geometry = axis.tile_geometry(
            work_area,
            axis.main_location(work_area),
            requested_extent.max(1),
        );
        axis.main_size(self.root.minimum_size(geometry, gap, minimum_sizes))
            .max(1)
    }
}

impl<WindowId> ScrollingRow<WindowId>
where
    WindowId: Clone + Eq,
{
    fn empty() -> Self {
        Self {
            columns: Vec::new(),
            active: None,
            axis: LayoutAxis::Horizontal,
            viewport_extent: 0,
            viewport_gap: 0,
            view_start: None,
            maximize_area: None,
            view_to_restore: None,
            scroll_origin: None,
            needs_reveal: true,
            preview_view_locked: false,
            resize_view_anchored: false,
        }
    }

    fn position(&self, window: &WindowId) -> Option<usize> {
        self.columns
            .iter()
            .position(|column| column.contains(window))
    }

    fn column_position(&self, window: &WindowId) -> Option<usize> {
        self.position(window)
    }

    fn widths(
        &self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        axis: LayoutAxis,
    ) -> Vec<i64> {
        let work_width = axis.main_extent(work_area).max(1);
        let maximize_width = self
            .maximize_area
            .map_or(work_width, |area| axis.main_extent(area).max(1));
        self.columns
            .iter()
            .map(|column| {
                let requested = if column.maximized {
                    i64::from(maximize_width)
                } else {
                    (f64::from(work_width) * column.width_fraction)
                        .round()
                        .clamp(1.0, f64::from(work_width)) as i64
                };
                requested.max(i64::from(column.main_minimum(
                    work_area,
                    gap,
                    minimum_sizes,
                    axis,
                    requested.clamp(1, i64::from(i32::MAX)) as i32,
                )))
            })
            .collect()
    }

    fn maximize_area_or(&self, work_area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        self.maximize_area.unwrap_or(work_area)
    }

    fn active_view_area(&self, work_area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        if self
            .columns
            .get(self.active_index())
            .is_some_and(|column| column.maximized)
        {
            self.maximize_area_or(work_area)
        } else {
            work_area
        }
    }

    fn centers(widths: &[i64], gap: i32) -> Vec<f64> {
        let mut column_start = 0_i64;
        widths
            .iter()
            .map(|width| {
                let center = column_start.saturating_add(*width / 2) as f64;
                column_start = column_start
                    .saturating_add(*width)
                    .saturating_add(i64::from(gap));
                center
            })
            .collect()
    }

    fn active_index(&self) -> usize {
        self.active
            .as_ref()
            .and_then(|active| self.column_position(active))
            .unwrap_or_else(|| self.columns.len().saturating_sub(1))
    }

    fn strip_extent(widths: &[i64], gap: i32) -> f64 {
        let gaps = widths.len().saturating_sub(1) as i64 * i64::from(gap);
        widths.iter().copied().sum::<i64>().saturating_add(gaps) as f64
    }

    fn column_strip_start(widths: &[i64], gap: i32, column_index: usize) -> f64 {
        widths.iter().take(column_index).fold(0_i64, |x, width| {
            x.saturating_add(*width).saturating_add(i64::from(gap))
        }) as f64
    }

    fn centered_view_start(widths: &[i64], gap: i32, active_index: usize, extent: i32) -> f64 {
        Self::column_strip_start(widths, gap, active_index) + widths[active_index] as f64 / 2.0
            - f64::from(extent) / 2.0
    }

    fn constrain_view_start(view_start: f64, strip_extent: f64, viewport_extent: i32) -> f64 {
        let viewport_extent = f64::from(viewport_extent);
        if strip_extent <= viewport_extent {
            view_start.clamp(strip_extent - viewport_extent, 0.0)
        } else {
            view_start.clamp(0.0, strip_extent - viewport_extent)
        }
    }

    fn reveal_active(
        view_start: f64,
        widths: &[i64],
        gap: i32,
        active_index: usize,
        viewport_extent: i32,
    ) -> f64 {
        let active_start = Self::column_strip_start(widths, gap, active_index);
        let active_end = active_start + widths[active_index] as f64;
        let viewport_end = view_start + f64::from(viewport_extent);
        if active_start < view_start {
            active_start
        } else if active_end > viewport_end {
            active_end - f64::from(viewport_extent)
        } else {
            view_start
        }
    }

    fn resolved_view_start(
        &self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> f64 {
        let extent = axis.main_extent(self.active_view_area(work_area)).max(1);
        let widths = self.widths(work_area, gap, minimum_sizes, axis);
        let active_index = self.active_index();
        let compatible = self.axis == axis
            && self.viewport_extent == extent
            && self.viewport_gap == gap
            && self.view_start.is_some();
        let mut view_start = if compatible {
            self.view_start.unwrap_or(0.0)
        } else {
            Self::centered_view_start(&widths, gap, active_index, extent)
        };
        if compatible
            && (self.preview_view_locked || (self.resize_view_anchored && !self.needs_reveal))
        {
            return view_start;
        }
        if self.needs_reveal && compatible {
            view_start = Self::reveal_active(view_start, &widths, gap, active_index, extent);
        }
        Self::constrain_view_start(view_start, Self::strip_extent(&widths, gap), extent)
    }

    fn column_view_offset(
        &self,
        window: &WindowId,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> Option<f64> {
        let column_index = self.position(window)?;
        let widths = self.widths(work_area, gap, minimum_sizes, axis);
        Some(
            Self::column_strip_start(&widths, gap, column_index)
                - self.resolved_view_start(work_area, gap, axis, minimum_sizes),
        )
    }

    fn lock_preview_column_offset(
        &mut self,
        window: &WindowId,
        offset: f64,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> bool {
        let Some(column_index) = self.position(window) else {
            return false;
        };
        let widths = self.widths(work_area, gap, minimum_sizes, axis);
        self.axis = axis;
        self.viewport_extent = axis.main_extent(self.active_view_area(work_area)).max(1);
        self.viewport_gap = gap;
        self.view_start = Some(Self::column_strip_start(&widths, gap, column_index) - offset);
        self.scroll_origin = None;
        self.needs_reveal = false;
        self.preview_view_locked = true;
        true
    }

    fn prepare_arrange(
        &mut self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) {
        if self.columns.is_empty() {
            return;
        }
        let extent = axis.main_extent(self.active_view_area(work_area)).max(1);
        if self.needs_reveal
            || self.axis != axis
            || self.viewport_extent != extent
            || self.viewport_gap != gap
        {
            self.resize_view_anchored = false;
        }
        self.view_start = Some(self.resolved_view_start(work_area, gap, axis, minimum_sizes));
        self.axis = axis;
        self.viewport_extent = extent;
        self.viewport_gap = gap;
        self.needs_reveal = false;
    }

    fn extract(&mut self, window: &WindowId) -> Option<ExtractedScrollingLeaf<WindowId>> {
        let column_index = self.position(window)?;
        let active_index = self.active_index();
        let was_active = self.active.as_ref() == Some(window);
        let column_width_fraction = self.columns[column_index].width_fraction;
        let cross_extent = self.columns[column_index].cross_extent;
        let maximized = self.columns[column_index].maximized;
        let removes_column = self.columns[column_index].root.leaf_count() == 1;

        if removes_column {
            if column_index < active_index && self.viewport_extent > 0 {
                let removed_width = (f64::from(self.viewport_extent) * column_width_fraction)
                    .round()
                    .clamp(1.0, f64::from(self.viewport_extent));
                self.view_start = self
                    .view_start
                    .map(|start| start - removed_width - f64::from(self.viewport_gap));
            }
            self.columns.remove(column_index);
            if self.columns.is_empty() {
                self.active = None;
            } else if was_active {
                let next = column_index.saturating_sub(1).min(self.columns.len() - 1);
                self.active = Some(self.columns[next].active.clone());
            }
        } else {
            let column = &mut self.columns[column_index];
            let placeholder = DwindleNode::Window(column.active.clone());
            let root = std::mem::replace(&mut column.root, placeholder);
            let (root, removed) = root.remove(window);
            debug_assert!(removed, "located scrolling tile must be removable");
            column.root = root.expect("multi-tile scrolling column must retain a root");
            if column.active == *window {
                column.active = column.root.last_window().clone();
            }
            if was_active {
                self.active = Some(column.active.clone());
            }
        }
        self.scroll_origin = None;
        self.resize_view_anchored = false;
        self.needs_reveal |= was_active;
        Some(ExtractedScrollingLeaf {
            window: window.clone(),
            column_width_fraction,
            cross_extent,
            maximized,
        })
    }

    fn insert_beside(
        &mut self,
        extracted: ExtractedScrollingLeaf<WindowId>,
        target: &WindowId,
        direction: LayoutDirection,
    ) -> bool {
        let Some(column_index) = self.position(target) else {
            return false;
        };
        debug_assert!(!extracted.maximized);
        let moved = extracted.window;
        let column = &mut self.columns[column_index];
        let inserted = column.split_window_beside(target, moved.clone(), direction);
        debug_assert!(inserted, "located scrolling target must remain splittable");
        if !inserted {
            return false;
        }
        column.active = moved.clone();
        self.active = Some(moved);
        self.scroll_origin = None;
        self.needs_reveal = true;
        true
    }

    fn set_maximized(&mut self, window: &WindowId, maximized: bool) -> bool {
        let Some(column_index) = self.position(window) else {
            return false;
        };
        if self.columns[column_index].maximized == maximized {
            return false;
        }

        self.scroll_origin = None;
        if maximized {
            self.view_to_restore = Some(ScrollingViewSnapshot {
                axis: self.axis,
                viewport_extent: self.viewport_extent,
                viewport_gap: self.viewport_gap,
                view_start: self.view_start,
            });
            if self.columns[column_index].root.leaf_count() > 1 {
                let extracted = self
                    .extract(window)
                    .expect("located scrolling tile must remain extractable");
                let mut column =
                    ScrollingColumn::single(window.clone(), extracted.column_width_fraction);
                column.maximized = true;
                self.columns.insert(column_index + 1, column);
            } else {
                self.columns[column_index].maximized = true;
            }
            self.active = Some(window.clone());
            self.needs_reveal = true;
        } else {
            self.columns[column_index].maximized = false;
            self.active = Some(window.clone());
            if let Some(snapshot) = self.view_to_restore.take() {
                self.axis = snapshot.axis;
                self.viewport_extent = snapshot.viewport_extent;
                self.viewport_gap = snapshot.viewport_gap;
                self.view_start = snapshot.view_start;
                self.needs_reveal = false;
            } else {
                self.needs_reveal = true;
            }
        }
        true
    }

    fn scroll_horizontally(
        &mut self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        delta_x: f64,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> bool {
        if self.columns.len() < 2 || !delta_x.is_finite() || delta_x == 0.0 {
            return false;
        }
        self.prepare_arrange(work_area, gap, axis, minimum_sizes);
        let extent = axis.main_extent(self.active_view_area(work_area)).max(1);
        let widths = self.widths(work_area, gap, minimum_sizes, axis);
        let strip_extent = Self::strip_extent(&widths, gap);
        let current = self.view_start.unwrap_or(0.0);
        self.scroll_origin.get_or_insert(current);
        let next = Self::constrain_view_start(current - delta_x, strip_extent, extent);
        if (next - current).abs() < f64::EPSILON {
            return false;
        }
        self.view_start = Some(next);
        self.resize_view_anchored = false;
        true
    }

    fn finish_horizontal_scroll(
        &mut self,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        cancelled: bool,
        projected_translation: Option<f64>,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> Option<WindowId> {
        if self.columns.is_empty() {
            return None;
        }
        self.prepare_arrange(work_area, gap, axis, minimum_sizes);
        let extent = axis.main_extent(self.active_view_area(work_area)).max(1);
        let widths = self.widths(work_area, gap, minimum_sizes, axis);
        let centers = Self::centers(&widths, gap);
        let active_index = self.active_index();
        let selected_index = if cancelled {
            if let Some(origin) = self.scroll_origin {
                self.view_start = Some(origin);
            }
            active_index
        } else {
            let nearest_index = |view_start: f64| {
                let viewport_center = view_start + f64::from(extent) / 2.0;
                centers
                    .iter()
                    .enumerate()
                    .min_by(|(_, left), (_, right)| {
                        (**left - viewport_center)
                            .abs()
                            .total_cmp(&(**right - viewport_center).abs())
                    })
                    .map_or(active_index, |(index, _)| index)
            };
            let tracked_index = nearest_index(self.view_start.unwrap_or(0.0));
            if tracked_index != active_index {
                tracked_index
            } else if let Some(projected_translation) =
                projected_translation.filter(|translation| translation.is_finite())
            {
                let projected_view_start =
                    self.scroll_origin.unwrap_or(0.0) - projected_translation;
                match nearest_index(projected_view_start).cmp(&active_index) {
                    std::cmp::Ordering::Less => active_index.saturating_sub(1),
                    std::cmp::Ordering::Equal => active_index,
                    std::cmp::Ordering::Greater => {
                        active_index.saturating_add(1).min(centers.len() - 1)
                    }
                }
            } else {
                tracked_index
            }
        };
        let selected = self.columns[selected_index].active.clone();
        self.active = Some(selected.clone());
        self.scroll_origin = None;
        if !cancelled && selected_index != active_index {
            self.needs_reveal = true;
            self.prepare_arrange(work_area, gap, axis, minimum_sizes);
        }
        Some(selected)
    }

    fn resize_from_keyboard(
        &mut self,
        request: &LayoutKeyboardResizeRequest<WindowId>,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        maximum_sizes: &[(WindowId, Size<i32, Logical>)],
        default_fraction: f64,
    ) -> bool {
        let Some(index) = self.position(&request.window) else {
            return false;
        };
        if self.columns[index].maximized {
            return false;
        }
        let gap = request.gap.max(0);
        let axis = self.axis;
        let extent = self.widths(request.work_area, gap, minimum_sizes, axis)[index]
            .clamp(1, i64::from(i32::MAX)) as i32;
        let geometry = axis.tile_geometry(
            request.work_area,
            axis.main_location(request.work_area),
            extent,
        );
        // A preset sizes the whole column, never a split inside it.
        if request.change != LayoutSizeChange::NextPreset
            && let Some(changed) =
                self.columns[index]
                    .root
                    .resize_from_keyboard(request, geometry, minimum_sizes)
        {
            self.needs_reveal |= changed;
            return changed;
        }
        if request.axis != axis {
            return self.columns[index].root.leaf_count() == 1
                && self.columns[index].resize_cross_axis(
                    request.change,
                    geometry,
                    axis,
                    minimum_sizes,
                    maximum_sizes,
                );
        }
        let work_extent = axis.main_extent(request.work_area).max(1);
        let next = match request.change {
            LayoutSizeChange::Adjust(delta) if delta.is_finite() && delta != 0.0 => {
                ((f64::from(extent) + delta) / f64::from(work_extent))
                    .clamp(MIN_SCROLLING_COLUMN_FRACTION, 1.0)
            }
            LayoutSizeChange::Adjust(_) => return false,
            LayoutSizeChange::Reset => default_fraction,
            LayoutSizeChange::NextPreset => next_preset_fraction(extent, work_extent),
        };
        let column = &mut self.columns[index];
        let requested_extent = (f64::from(work_extent) * next).round() as i32;
        let next_extent = requested_extent.max(column.main_minimum(
            request.work_area,
            gap,
            minimum_sizes,
            axis,
            requested_extent,
        ));
        if matches!(request.change, LayoutSizeChange::Adjust(_)) && next_extent == extent {
            return false;
        }
        let changed = (column.width_fraction - next).abs() > f64::EPSILON;
        column.width_fraction = next;
        self.needs_reveal |= changed;
        changed
    }

    fn resize(
        &mut self,
        request: &LayoutResizeRequest<WindowId>,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        maximum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> bool {
        let Some(column_index) = self.position(&request.window) else {
            return false;
        };
        let gap = request.gap.max(0);
        let axis = self.axis;
        let column_area = if self.columns[column_index].maximized {
            self.maximize_area_or(request.work_area)
        } else {
            request.work_area
        };
        let column_extent = self.widths(request.work_area, gap, minimum_sizes, axis)[column_index]
            .clamp(1, i64::from(i32::MAX)) as i32;
        let full_column_geometry =
            axis.tile_geometry(column_area, axis.main_location(column_area), column_extent);
        let column_geometry = self.columns[column_index].geometry(
            full_column_geometry,
            axis,
            minimum_sizes,
            maximum_sizes,
        );
        self.prepare_arrange(request.work_area, gap, axis, minimum_sizes);
        // Measure the selected leaf, since a column can contain main-axis splits.
        // Its opposite border, rather than the column's center, is the anchor.
        let leaf_geometry = |column: &ScrollingColumn<WindowId>, geometry| {
            let mut placements = Vec::new();
            column
                .root
                .arrange(geometry, gap, minimum_sizes, &mut placements);
            placements
                .into_iter()
                .find(|placement| placement.window == request.window)
                .expect("resized scrolling leaf must remain in its column")
                .geometry
        };
        let before = leaf_geometry(&self.columns[column_index], column_geometry);
        self.columns[column_index]
            .root
            .retain_split_axes(column_geometry, gap, minimum_sizes);
        let resized = self.columns[column_index].root.resize_window(
            &request.window,
            column_geometry,
            gap,
            request.edges,
            request.delta_x,
            request.delta_y,
        );
        let (main_extent, main_delta, main_leading, main_trailing) = match self.axis {
            LayoutAxis::Horizontal => (
                request.work_area.size.w,
                request.delta_x,
                request.edges.left,
                request.edges.right,
            ),
            LayoutAxis::Vertical => (
                request.work_area.size.h,
                request.delta_y,
                request.edges.top,
                request.edges.bottom,
            ),
        };
        let main_boundary_resized = match axis {
            LayoutAxis::Horizontal => resized.horizontal,
            LayoutAxis::Vertical => resized.vertical,
        };
        let mut changed = resized.changed;
        if !self.columns[column_index].maximized
            && self.columns[column_index].root.leaf_count() == 1
        {
            // Like niri's topmost tile: leading cross-edge drags are ignored.
            let (trailing, leading, delta) = match axis {
                LayoutAxis::Horizontal => {
                    (request.edges.bottom, request.edges.top, request.delta_y)
                }
                LayoutAxis::Vertical => (request.edges.right, request.edges.left, request.delta_x),
            };
            if trailing && !leading {
                changed |= self.columns[column_index].resize_cross_axis(
                    LayoutSizeChange::Adjust(delta),
                    full_column_geometry,
                    axis,
                    minimum_sizes,
                    maximum_sizes,
                );
            }
        }
        if !main_boundary_resized
            && main_delta.is_finite()
            && main_extent > 0
            && (main_leading || main_trailing)
        {
            let column = &mut self.columns[column_index];
            let signed_delta = if main_leading && !main_trailing {
                -main_delta
            } else {
                main_delta
            };
            let next = (column.width_fraction + signed_delta / f64::from(main_extent))
                .clamp(MIN_SCROLLING_COLUMN_FRACTION, 1.0);
            if (next - column.width_fraction).abs() >= f64::EPSILON {
                column.width_fraction = next;
                changed = true;
            }
        }
        if changed {
            let next_extent = self.widths(request.work_area, gap, minimum_sizes, axis)[column_index]
                .clamp(1, i64::from(i32::MAX)) as i32;
            let after = leaf_geometry(
                &self.columns[column_index],
                self.columns[column_index].geometry(
                    axis.tile_geometry(column_area, axis.main_location(column_area), next_extent),
                    axis,
                    minimum_sizes,
                    maximum_sizes,
                ),
            );
            let fixed_border = |geometry| {
                i64::from(axis.main_location(geometry))
                    + if main_leading && !main_trailing {
                        i64::from(axis.main_extent(geometry))
                    } else {
                        0
                    }
            };
            let shift = (fixed_border(after) - fixed_border(before)) as f64;
            self.view_start = self.view_start.map(|start| start + shift);
            self.scroll_origin = None;
            self.needs_reveal = false;
            // Keep the anchor through subsequent arrangement passes, even if
            // resizing leaves blank space at a strip end. Navigation releases it.
            self.resize_view_anchored = true;
        }
        changed
    }

    fn arrange(
        &self,
        work_area: Rectangle<i32, Logical>,
        requested_gap: i32,
        minimum_sizes: &[(WindowId, Size<i32, Logical>)],
        maximum_sizes: &[(WindowId, Size<i32, Logical>)],
    ) -> Vec<LayoutPlacement<WindowId>> {
        if self.columns.is_empty() {
            return Vec::new();
        }

        let axis = self.axis;
        let gap = requested_gap.max(0);
        let widths = self.widths(work_area, gap, minimum_sizes, axis);
        let view_start = self.resolved_view_start(work_area, gap, axis, minimum_sizes);
        let main_origin = axis.main_location(self.active_view_area(work_area));
        let mut column_start = 0_i64;
        let mut placements = Vec::new();
        for (column, width) in self.columns.iter().zip(widths) {
            let location = (f64::from(main_origin) + column_start as f64 - view_start)
                .round()
                .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            let width = width.clamp(1, i64::from(i32::MAX)) as i32;
            column_start = column_start
                .saturating_add(i64::from(width))
                .saturating_add(i64::from(gap));
            let column_area = if column.maximized {
                self.maximize_area_or(work_area)
            } else {
                work_area
            };
            let column_geometry = column.geometry(
                axis.tile_geometry(column_area, location, width),
                axis,
                minimum_sizes,
                maximum_sizes,
            );
            let column_minimum = column
                .root
                .minimum_size(column_geometry, gap, minimum_sizes);
            let column_geometry = Rectangle::new(
                column_geometry.loc,
                Size::from((
                    column_geometry.size.w.max(column_minimum.w),
                    column_geometry.size.h.max(column_minimum.h),
                )),
            );
            column
                .root
                .arrange(column_geometry, gap, minimum_sizes, &mut placements);
        }
        placements
    }
}

impl<WindowId> WindowLayout<WindowId> for ScrollingLayout<WindowId>
where
    WindowId: Clone + Debug + Eq + 'static,
{
    fn snapshot(&self) -> Box<dyn WindowLayout<WindowId>> {
        Box::new(self.clone())
    }

    fn kind(&self) -> WindowLayoutKind {
        WindowLayoutKind::Scrolling
    }

    fn insert(&mut self, insertion: LayoutInsertion<WindowId>) {
        self.remove(&insertion.window);
        let row = self
            .rows
            .entry(insertion.space)
            .or_insert_with(ScrollingRow::empty);
        let index = insertion
            .anchor
            .as_ref()
            .and_then(|anchor| row.column_position(anchor))
            .map_or(row.columns.len(), |anchor| anchor + 1);
        row.columns.insert(
            index,
            ScrollingColumn::single(insertion.window.clone(), self.default_column_fraction),
        );
        row.active = Some(insertion.window);
        row.scroll_origin = None;
        row.needs_reveal = true;
    }

    fn remove(&mut self, window: &WindowId) -> bool {
        let space = self
            .rows
            .iter()
            .find_map(|(space, row)| row.position(window).map(|_| *space));
        let Some(space) = space else {
            return false;
        };
        let row = self.rows.get_mut(&space).expect("located scrolling row");
        let removed = row.extract(window).is_some();
        if row.columns.is_empty() {
            self.rows.remove(&space);
        }
        if removed {
            remove_layout_minimum_size(&mut self.minimum_sizes, window);
            remove_layout_minimum_size(&mut self.maximum_sizes, window);
        }
        removed
    }

    fn contains(&self, window: &WindowId) -> bool {
        self.rows.values().any(|row| row.position(window).is_some())
    }

    fn space_for(&self, window: &WindowId) -> Option<LayoutSpace> {
        self.rows
            .iter()
            .find_map(|(space, row)| row.position(window).map(|_| *space))
    }

    fn move_to_space(&mut self, window: &WindowId, destination: LayoutSpace) -> bool {
        let Some(source) = self.space_for(window) else {
            return false;
        };
        if source == destination {
            return false;
        }
        let extracted = self
            .rows
            .get_mut(&source)
            .and_then(|row| row.extract(window))
            .expect("located scrolling leaf must be removable");
        if self.rows[&source].columns.is_empty() {
            self.rows.remove(&source);
        }
        let row = self
            .rows
            .entry(destination)
            .or_insert_with(ScrollingRow::empty);
        row.columns.push(ScrollingColumn::single(
            extracted.window.clone(),
            extracted.column_width_fraction,
        ));
        row.active = Some(extracted.window.clone());
        row.scroll_origin = None;
        row.needs_reveal = true;
        if extracted.maximized {
            row.set_maximized(&extracted.window, true);
        }
        true
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.minimum_sizes.clear();
        self.maximum_sizes.clear();
    }

    fn update_minimum_size(&mut self, window: &WindowId, minimum: Size<i32, Logical>) -> bool {
        self.contains(window)
            && update_layout_minimum_size(&mut self.minimum_sizes, window, minimum)
    }

    fn update_maximum_size(&mut self, window: &WindowId, maximum: Size<i32, Logical>) -> bool {
        if !self.contains(window) {
            return false;
        }
        let maximum = Size::from((maximum.w.max(0), maximum.h.max(0)));
        if let Some((_, current)) = self.maximum_sizes.iter_mut().find(|(id, _)| id == window) {
            if *current == maximum {
                return false;
            }
            *current = maximum;
        } else {
            self.maximum_sizes.push((window.clone(), maximum));
        }
        true
    }

    fn rebuild(&mut self, insertions: Vec<LayoutInsertion<WindowId>>) {
        let previous_rows = std::mem::take(&mut self.rows);
        let previous_widths = previous_rows
            .values()
            .flat_map(|row| &row.columns)
            .flat_map(|column| {
                column
                    .root
                    .window_ids()
                    .into_iter()
                    .map(|window| (window, column.width_fraction))
            })
            .collect::<Vec<_>>();

        for (space, previous) in previous_rows {
            let previous_active_index = previous
                .active
                .as_ref()
                .and_then(|active| previous.column_position(active));
            let columns = previous
                .columns
                .into_iter()
                .filter_map(|column| {
                    let ScrollingColumn {
                        root,
                        mut active,
                        width_fraction,
                        cross_extent,
                        maximized,
                    } = column;
                    let previous_count = root.leaf_count();
                    let root = root.retained(&|window| {
                        insertions.iter().any(|insertion| {
                            insertion.space == space && insertion.window == *window
                        })
                    })?;
                    if !root.contains(&active) {
                        active = root.last_window().clone();
                    }
                    let cross_extent = if previous_count == root.leaf_count() {
                        cross_extent
                    } else {
                        None
                    };
                    Some(ScrollingColumn {
                        root,
                        active,
                        width_fraction,
                        cross_extent,
                        maximized,
                    })
                })
                .collect::<Vec<_>>();
            if columns.is_empty() {
                continue;
            }
            let active = previous
                .active
                .filter(|active| columns.iter().any(|column| column.contains(active)))
                .or_else(|| {
                    previous_active_index
                        .map(|index| columns[index.min(columns.len() - 1)].active.clone())
                })
                .or_else(|| Some(columns[0].active.clone()));
            self.rows.insert(
                space,
                ScrollingRow {
                    columns,
                    active,
                    axis: previous.axis,
                    viewport_extent: previous.viewport_extent,
                    viewport_gap: previous.viewport_gap,
                    view_start: previous.view_start,
                    maximize_area: previous.maximize_area,
                    view_to_restore: previous.view_to_restore,
                    scroll_origin: None,
                    needs_reveal: true,
                    preview_view_locked: false,
                    resize_view_anchored: false,
                },
            );
        }

        for insertion in insertions {
            if self.contains(&insertion.window) {
                continue;
            }
            let width_fraction = previous_widths
                .iter()
                .find_map(|(window, width)| (window == &insertion.window).then_some(*width))
                .unwrap_or(self.default_column_fraction);
            let row = self
                .rows
                .entry(insertion.space)
                .or_insert_with(ScrollingRow::empty);
            let index = insertion
                .anchor
                .as_ref()
                .and_then(|anchor| row.column_position(anchor))
                .map_or(row.columns.len(), |anchor| anchor + 1);
            row.columns.insert(
                index,
                ScrollingColumn::single(insertion.window.clone(), width_fraction),
            );
            row.active.get_or_insert(insertion.window);
            row.needs_reveal = true;
        }
    }

    fn activate(&mut self, window: &WindowId) -> bool {
        let Some(row) = self
            .rows
            .values_mut()
            .find(|row| row.position(window).is_some())
        else {
            return false;
        };
        let column_index = row
            .position(window)
            .expect("located scrolling tile must retain its position");
        let unchanged = row.active.as_ref() == Some(window)
            && row.columns[column_index].active == *window
            && row.scroll_origin.is_none();
        if row.active.as_ref() != Some(window) {
            row.view_to_restore = None;
        }
        row.columns[column_index].active = window.clone();
        row.active = Some(window.clone());
        row.scroll_origin = None;
        row.needs_reveal = true;
        !unchanged
    }

    fn swap(&mut self, first: &WindowId, second: &WindowId, preserve_sizes: bool) -> bool {
        if first == second
            || !self.contains(first)
            || !self.contains(second)
            || self.is_maximized(first)
            || self.is_maximized(second)
        {
            return false;
        }
        for row in self.rows.values_mut() {
            // Only independent tiles can carry their strip extent with them.
            // A split column shares its extent with leaves that are not moving.
            if preserve_sizes
                && let (Some(first_index), Some(second_index)) =
                    (row.position(first), row.position(second))
                && first_index != second_index
                && matches!(&row.columns[first_index].root, DwindleNode::Window(_))
                && matches!(&row.columns[second_index].root, DwindleNode::Window(_))
            {
                let first_cross = row.columns[first_index].cross_extent;
                row.columns[first_index].cross_extent = row.columns[second_index].cross_extent;
                row.columns[second_index].cross_extent = first_cross;
                let first_width = row.columns[first_index].width_fraction;
                row.columns[first_index].width_fraction = row.columns[second_index].width_fraction;
                row.columns[second_index].width_fraction = first_width;
            }
            let mut swapped = false;
            for column in &mut row.columns {
                swapped |= column.contains(first) || column.contains(second);
                column.root.swap_windows(first, second);
                if &column.active == first {
                    column.active = second.clone();
                } else if &column.active == second {
                    column.active = first.clone();
                }
            }
            if row.active.as_ref() == Some(first) {
                row.active = Some(second.clone());
            } else if row.active.as_ref() == Some(second) {
                row.active = Some(first.clone());
            }
            row.needs_reveal |= swapped;
        }
        true
    }

    fn move_beside(
        &mut self,
        window: &WindowId,
        target: &WindowId,
        direction: LayoutDirection,
    ) -> bool {
        if window == target
            || !self.contains(window)
            || !self.contains(target)
            || self.is_maximized(window)
            || self.is_maximized(target)
        {
            return false;
        }
        let source_space = self
            .space_for(window)
            .expect("located scrolling source must have a layout space");
        let destination_space = self
            .space_for(target)
            .expect("located scrolling target must have a layout space");
        let extracted = self
            .rows
            .get_mut(&source_space)
            .and_then(|row| row.extract(window))
            .expect("validated scrolling source must be removable");
        if self.rows[&source_space].columns.is_empty() {
            self.rows.remove(&source_space);
        }
        let inserted = self
            .rows
            .get_mut(&destination_space)
            .is_some_and(|row| row.insert_beside(extracted, target, direction));
        debug_assert!(
            inserted,
            "validated scrolling target must remain insertable"
        );
        inserted
    }

    fn column_insertion_target(
        &self,
        space: LayoutSpace,
        window: &WindowId,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        location: Point<i32, Logical>,
    ) -> Option<(WindowId, bool)> {
        let row = self.rows.get(&space)?;
        if row.columns.len() < 2 || gap <= 0 || !work_area.contains(location) {
            return None;
        }
        let axis = row.axis;
        let widths = row.widths(work_area, gap, &self.minimum_sizes, axis);
        let view_start = row.resolved_view_start(work_area, gap, axis, &self.minimum_sizes);
        let origin = f64::from(axis.main_location(row.active_view_area(work_area)));
        let position = match axis {
            LayoutAxis::Horizontal => location.x,
            LayoutAxis::Vertical => location.y,
        };
        let mut start = 0_i64;
        for (index, columns) in row.columns.windows(2).enumerate() {
            let end = start.saturating_add(widths[index]);
            let gap_start = (origin + end as f64 - view_start).round();
            let gap_end = gap_start + f64::from(gap);
            if f64::from(position) >= gap_start && f64::from(position) < gap_end {
                // Prefer insertion before the next column. If that column is
                // the dragged leaf itself, use the previous column as anchor.
                return columns[1]
                    .root
                    .window_ids()
                    .into_iter()
                    .find(|candidate| candidate != window)
                    .map(|target| (target, true))
                    .or_else(|| {
                        columns[0]
                            .root
                            .window_ids()
                            .into_iter()
                            .find(|candidate| candidate != window)
                            .map(|target| (target, false))
                    });
            }
            start = end.saturating_add(i64::from(gap));
        }
        None
    }

    fn move_to_column(&mut self, window: &WindowId, target: &WindowId, before: bool) -> bool {
        if window == target || self.is_maximized(window) || self.is_maximized(target) {
            return false;
        }
        let Some(source_space) = self.space_for(window) else {
            return false;
        };
        let Some(destination_space) = self.space_for(target) else {
            return false;
        };
        let source_row = &self.rows[&source_space];
        let source_index = source_row
            .position(window)
            .expect("located scrolling source");
        let destination_index = self.rows[&destination_space]
            .position(target)
            .expect("located scrolling target");
        if source_space == destination_space
            && source_row.columns[source_index].root.leaf_count() == 1
            && ((before && source_index + 1 == destination_index)
                || (!before && destination_index + 1 == source_index))
        {
            return false;
        }
        let preserve_cross_extent = source_space == destination_space
            && source_row.columns[source_index].root.leaf_count() == 1;
        let extracted = self
            .rows
            .get_mut(&source_space)
            .and_then(|row| row.extract(window))
            .expect("validated scrolling source must be removable");
        if self.rows[&source_space].columns.is_empty() {
            self.rows.remove(&source_space);
        }
        let row = self
            .rows
            .get_mut(&destination_space)
            .expect("target column must remain after extracting the source");
        let index = row.position(target).expect("located scrolling target") + usize::from(!before);
        let mut column =
            ScrollingColumn::single(extracted.window.clone(), extracted.column_width_fraction);
        if preserve_cross_extent {
            column.cross_extent = extracted.cross_extent;
        }
        row.columns.insert(index, column);
        row.active = Some(extracted.window);
        row.scroll_origin = None;
        row.needs_reveal = true;
        true
    }

    fn move_beside_for_preview(
        &mut self,
        window: &WindowId,
        target: &WindowId,
        direction: LayoutDirection,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
    ) -> bool {
        let Some(destination_space) = self.space_for(target) else {
            return false;
        };
        let gap = gap.max(0);
        let target_offset = {
            let (rows, minimum_sizes) = (&mut self.rows, &self.minimum_sizes);
            let Some(row) = rows.get_mut(&destination_space) else {
                return false;
            };
            row.prepare_arrange(work_area, gap, axis, minimum_sizes);
            row.column_view_offset(target, work_area, gap, axis, minimum_sizes)
        };
        let Some(target_offset) = target_offset else {
            return false;
        };
        if !self.move_beside(window, target, direction) {
            return false;
        }
        let (rows, minimum_sizes) = (&mut self.rows, &self.minimum_sizes);
        let locked = rows.get_mut(&destination_space).is_some_and(|row| {
            row.lock_preview_column_offset(
                target,
                target_offset,
                work_area,
                gap,
                axis,
                minimum_sizes,
            )
        });
        debug_assert!(locked, "preview target must retain its scrolling column");
        true
    }

    fn set_default_column_fraction(&mut self, fraction: f64) {
        if fraction.is_finite() {
            self.default_column_fraction = fraction.clamp(MIN_SCROLLING_COLUMN_FRACTION, 1.0);
        }
    }

    fn set_maximize_area(&mut self, space: LayoutSpace, maximize_area: Rectangle<i32, Logical>) {
        let Some(row) = self.rows.get_mut(&space) else {
            return;
        };
        if row.maximize_area != Some(maximize_area) {
            row.maximize_area = Some(maximize_area);
            row.needs_reveal = true;
        }
    }

    fn set_maximized(&mut self, window: &WindowId, maximized: bool) -> bool {
        self.rows
            .values_mut()
            .find(|row| row.position(window).is_some())
            .is_some_and(|row| row.set_maximized(window, maximized))
    }

    fn is_maximized(&self, window: &WindowId) -> bool {
        self.rows.values().any(|row| {
            row.position(window)
                .is_some_and(|column| row.columns[column].maximized)
        })
    }

    fn resize_from_keyboard(&mut self, request: LayoutKeyboardResizeRequest<WindowId>) -> bool {
        let Some(row) = self
            .rows
            .values_mut()
            .find(|row| row.position(&request.window).is_some())
        else {
            return false;
        };
        row.resize_from_keyboard(
            &request,
            &self.minimum_sizes,
            &self.maximum_sizes,
            self.default_column_fraction,
        )
    }

    fn resize(&mut self, request: LayoutResizeRequest<WindowId>) -> bool {
        let Some(row) = self
            .rows
            .values_mut()
            .find(|row| row.position(&request.window).is_some())
        else {
            return false;
        };
        row.resize(&request, &self.minimum_sizes, &self.maximum_sizes)
    }

    fn prepare_arrange(
        &mut self,
        space: LayoutSpace,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
    ) {
        let (rows, minimum_sizes) = (&mut self.rows, &self.minimum_sizes);
        if let Some(row) = rows.get_mut(&space) {
            row.prepare_arrange(work_area, gap.max(0), axis, minimum_sizes);
        }
    }

    fn scroll_horizontally(
        &mut self,
        space: LayoutSpace,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        delta_x: f64,
    ) -> bool {
        let (rows, minimum_sizes) = (&mut self.rows, &self.minimum_sizes);
        rows.get_mut(&space).is_some_and(|row| {
            row.scroll_horizontally(work_area, gap.max(0), axis, delta_x, minimum_sizes)
        })
    }

    fn finish_horizontal_scroll(
        &mut self,
        space: LayoutSpace,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
        axis: LayoutAxis,
        cancelled: bool,
        projected_translation: Option<f64>,
    ) -> Option<WindowId> {
        let (rows, minimum_sizes) = (&mut self.rows, &self.minimum_sizes);
        rows.get_mut(&space)?.finish_horizontal_scroll(
            work_area,
            gap.max(0),
            axis,
            cancelled,
            projected_translation,
            minimum_sizes,
        )
    }

    fn arrange(
        &self,
        space: LayoutSpace,
        work_area: Rectangle<i32, Logical>,
        gap: i32,
    ) -> Vec<LayoutPlacement<WindowId>> {
        self.rows.get(&space).map_or_else(Vec::new, |row| {
            row.arrange(work_area, gap, &self.minimum_sizes, &self.maximum_sizes)
        })
    }
}

fn resolved_split_axis(
    requested: Option<LayoutAxis>,
    geometry: Rectangle<i32, Logical>,
) -> LayoutAxis {
    requested.unwrap_or_else(|| {
        if geometry.size.w >= geometry.size.h {
            LayoutAxis::Horizontal
        } else {
            LayoutAxis::Vertical
        }
    })
}

fn split_geometry_on_axis(
    geometry: Rectangle<i32, Logical>,
    requested_gap: i32,
    requested_ratio: f64,
    axis: LayoutAxis,
) -> (Rectangle<i32, Logical>, Rectangle<i32, Logical>) {
    split_geometry_on_axis_with_minimums(
        geometry,
        requested_gap,
        requested_ratio,
        Size::from((1, 1)),
        Size::from((1, 1)),
        axis,
    )
}

fn split_geometry_on_axis_with_minimums(
    geometry: Rectangle<i32, Logical>,
    requested_gap: i32,
    requested_ratio: f64,
    first_minimum: Size<i32, Logical>,
    second_minimum: Size<i32, Logical>,
    axis: LayoutAxis,
) -> (Rectangle<i32, Logical>, Rectangle<i32, Logical>) {
    let horizontal = axis == LayoutAxis::Horizontal;
    let extent = if horizontal {
        geometry.size.w
    } else {
        geometry.size.h
    }
    .max(2);
    let gap = requested_gap.clamp(0, extent.saturating_sub(2));
    let available = extent.saturating_sub(gap);
    let ratio = if requested_ratio.is_finite() {
        requested_ratio.clamp(0.1, 0.9)
    } else {
        0.5
    };
    let requested_first = (f64::from(available) * ratio).round() as i32;
    let first_minimum_extent = if horizontal {
        first_minimum.w
    } else {
        first_minimum.h
    }
    .max(1);
    let second_minimum_extent = if horizontal {
        second_minimum.w
    } else {
        second_minimum.h
    }
    .max(1);
    let minimum_sum = first_minimum_extent.saturating_add(second_minimum_extent);
    let (first_extent, second_extent) = if minimum_sum <= available {
        let first_extent = requested_first.clamp(
            first_minimum_extent,
            available.saturating_sub(second_minimum_extent),
        );
        (first_extent, available.saturating_sub(first_extent))
    } else {
        // When the clients' combined minima cannot fit, preserve both
        // contracts and let the layout overflow the work area. Undersizing a
        // client is not a viable fallback: some toolkits will reject the
        // configure and can otherwise enter a configure/commit feedback loop.
        (first_minimum_extent, second_minimum_extent)
    };

    if horizontal {
        (
            Rectangle::new(
                geometry.loc,
                Size::from((first_extent, geometry.size.h.max(first_minimum.h))),
            ),
            Rectangle::new(
                Point::from((
                    geometry
                        .loc
                        .x
                        .saturating_add(first_extent)
                        .saturating_add(gap),
                    geometry.loc.y,
                )),
                Size::from((second_extent, geometry.size.h.max(second_minimum.h))),
            ),
        )
    } else {
        (
            Rectangle::new(
                geometry.loc,
                Size::from((geometry.size.w.max(first_minimum.w), first_extent)),
            ),
            Rectangle::new(
                Point::from((
                    geometry.loc.x,
                    geometry
                        .loc
                        .y
                        .saturating_add(first_extent)
                        .saturating_add(gap),
                )),
                Size::from((geometry.size.w.max(second_minimum.w), second_extent)),
            ),
        )
    }
}

#[cfg(test)]
mod tests;
