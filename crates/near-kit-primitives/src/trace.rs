#[cfg(feature = "tracing")]
pub(crate) use tracing::warn;

#[cfg(not(feature = "tracing"))]
macro_rules! noop_event {
    ($($args:tt)*) => {{}};
}

#[cfg(not(feature = "tracing"))]
pub(crate) use noop_event as warn;
