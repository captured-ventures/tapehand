//! The ops, one module each. To add one: write the module, add a line to `registry!` below.

use crate::OpSpec;

macro_rules! registry {
    ($($module:ident => $ty:ident,)*) => {
        $(pub mod $module;)*
        static REGISTRY: &[OpSpec] = &[$(crate::spec::<$module::$ty>(),)*];
    };
}

registry! {
    init => Init,
    add_track => AddTrack,
    remove_track => RemoveTrack,
    track => TrackOp,
    clip => ClipOp,
    edit => Edit,
    set => Set,
    insert => InsertOp,
    bus => BusOp,
    send => SendOp,
    duck => Duck,
    master => MasterOp,
    undo => Undo,
    history => History,
    info => Info,
    analyze => Analyze,
    detect => Detect,
    diff => Diff,
    plan => Plan,
    plugins => Plugins,
    schema => Schema,
    render => Render,
}

/// Every registered op, in registry order.
pub fn registry() -> &'static [OpSpec] { REGISTRY }
