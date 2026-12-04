// Which re-exports are referenced depends on other features, and rustc's
// unused-import tracking is unreliable across macro re-export chains, so
// allow unused here.
#[cfg(feature = "tracing")]
#[allow(unused_imports)]
pub(crate) use tracing::{Instrument, Span, debug, debug_span, field, info_span, trace};

#[cfg(not(feature = "tracing"))]
#[cfg_attr(not(feature = "rpc"), allow(dead_code, unused_macros))]
mod noop {
    #[derive(Clone, Debug)]
    pub(crate) struct Span;

    impl Span {
        pub(crate) fn current() -> Self {
            Span
        }

        pub(crate) fn record<Q: ?Sized, V>(&self, _field: &Q, _value: V) -> &Self {
            self
        }
    }

    /// No-op stand-in for `tracing::Instrument`: `.instrument(span)` returns
    /// the future unchanged.
    pub(crate) trait Instrument: Sized {
        fn instrument(self, _span: Span) -> Self {
            self
        }
    }

    impl<T> Instrument for T {}

    pub(crate) mod field {
        pub(crate) fn display<T>(value: T) -> T {
            value
        }

        pub(crate) fn debug<T>(value: T) -> T {
            value
        }
    }

    macro_rules! noop_event {
        ($($args:tt)*) => {{}};
    }

    macro_rules! noop_span {
        ($($args:tt)*) => {
            $crate::trace::Span
        };
    }

    pub(crate) use {noop_event, noop_span};
}

#[cfg(not(feature = "tracing"))]
#[allow(unused_imports)]
pub(crate) use noop::{
    Instrument, Span, field, noop_event as debug, noop_event as trace, noop_span as debug_span,
    noop_span as info_span,
};
