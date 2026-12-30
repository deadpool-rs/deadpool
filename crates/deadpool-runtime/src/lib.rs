#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![deny(
    nonstandard_style,
    rust_2018_idioms,
    rustdoc::broken_intra_doc_links,
    rustdoc::private_intra_doc_links
)]
#![forbid(non_ascii_idents, unsafe_code)]
#![warn(
    deprecated_in_future,
    missing_copy_implementations,
    missing_debug_implementations,
    missing_docs,
    unreachable_pub,
    unused_import_braces,
    unused_labels,
    unused_lifetimes,
    unused_qualifications,
    unused_results
)]
#![allow(clippy::uninlined_format_args)]

#![cfg_attr(feature = "custom", feature(oneshot_channel))]

use std::{any::Any, fmt, future::Future, time::Duration};
#[cfg(feature = "custom")]
use std::{pin::Pin, sync::Arc};

/// Enumeration for picking a runtime implementation.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Runtime {
    #[cfg(feature = "tokio_1")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio_1")))]
    /// [`tokio` 1.0](tokio_1) runtime.
    Tokio1,

    #[cfg(feature = "async-std_1")]
    #[cfg_attr(docsrs, doc(cfg(feature = "async-std_1")))]
    #[deprecated(
        note = "Support for `async-std` is deprecated and will be removed in a future version. Consider using `tokio_1` or `smol_2` instead."
    )]
    /// [`async-std` 1.0](async_std_1) runtime.
    AsyncStd1,

    #[cfg(feature = "smol_2")]
    #[cfg_attr(docsrs, doc(cfg(feature = "smol_2")))]
    /// `smol` 2.0 runtime.
    Smol2,

    #[cfg(feature = "custom")]
    #[cfg_attr(docsrs, doc(cfg(feature = "custom")))]
    /// Custom runtime.
    Custom(Arc<dyn CustomRuntime>),
}

#[cfg(feature = "custom")]
impl Runtime {
    /// Custom runtime.
    pub fn custom(rt: impl CustomRuntime + 'static) -> Self {
        Runtime::Custom(Arc::new(rt))
    }
}

#[cfg(feature = "custom")]
/// Runtime operations used by a custom [`Runtime`].
///
/// Implementations are stored behind an [`Arc`] and exposed through a trait
/// object. The trait is intentionally object-safe and implementations are
/// expected to be safe to share between tasks.
pub trait CustomRuntime: fmt::Debug + Send + Sync {
    /// Runs a future until it completes or `duration` elapses.
    ///
    /// Returns `Some(())` if the future completes before the timeout and `None`
    /// if the timeout expires. Dropping a timed-out future must cancel it.
    ///
    /// The returned future may borrow the input future, but both must live for
    /// at least `'a`.
    fn timeout<'a>(
        &self,
        duration: Duration,
        future: Pin<Box<dyn Future<Output = ()> + 'a>>,
    ) -> Pin<Box<dyn Future<Output = Option<()>> + 'a>>;

    /// Runs a blocking closure on a thread where blocking is acceptable.
    ///
    /// The returned future must complete only after the closure has finished.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnBlockingError`] if the blocking task is cancelled or
    /// panics.
    fn spawn_blocking(
        &self,
        f: Box<dyn FnOnce() + Send>,
    ) -> Pin<Box<dyn Future<Output = Result<(), SpawnBlockingError>> + Send + 'static>>;
}

/// Requires a [`Future`] to complete before the specified `duration` has
/// elapsed.
///
/// If the `future` completes before the `duration` has elapsed, then the
/// completed value is returned. Otherwise, an error is returned and
/// the `future` is canceled.
#[allow(unused_variables)]
pub async fn timeout<F>(runtime: &Runtime, duration: Duration, future: F) -> Option<F::Output>
where
    F: Future
{
    match runtime {
        #[cfg(feature = "tokio_1")]
        Runtime::Tokio1 => tokio_1::time::timeout(duration, future).await.ok(),
        #[cfg(feature = "async-std_1")]
        #[allow(deprecated)]
        Runtime::AsyncStd1 => async_std_1::future::timeout(duration, future).await.ok(),
        #[cfg(feature = "smol_2")]
        Runtime::Smol2 => {
            smol_2_futures_lite::future::or(async { Some(future.await) }, async {
                let _ = smol_2_async_io::Timer::after(duration).await;
                None
            })
            .await
        }
        #[cfg(feature = "custom")]
        Runtime::Custom(rt) => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<F::Output>(1);
            if rt.timeout(duration, Box::pin(async move { let _ = tx.send(future.await); })).await.is_none() {
                return None;
            }
            Some(rx.recv().expect("Failed to receive result from custom runtime"))
        }
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

/// Runs the given closure on a thread where blocking is acceptable.
///
/// # Errors
///
/// See [`SpawnBlockingError`] for details.
#[allow(unused_variables)]
pub async fn spawn_blocking<F, R>(runtime: &Runtime, f: F) -> Result<R, SpawnBlockingError>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    match runtime {
        #[cfg(feature = "tokio_1")]
        Runtime::Tokio1 => tokio_1::task::spawn_blocking(f).await.map_err(|e| {
            if e.is_cancelled() {
                SpawnBlockingError::Cancelled
            } else {
                SpawnBlockingError::Panic(e.into_panic())
            }
        }),
        #[cfg(feature = "async-std_1")]
        #[allow(deprecated)]
        Runtime::AsyncStd1 => Ok(async_std_1::task::spawn_blocking(f).await),
        #[cfg(feature = "smol_2")]
        Runtime::Smol2 => Ok(smol_2_blocking::unblock(f).await),
        #[cfg(feature = "custom")]
        Runtime::Custom(rt) => {
            let (tx, rx) = std::sync::oneshot::channel::<R>();
            rt.spawn_blocking(Box::new(move || {
                let _ = tx.send(f());
            }))
            .await?;
            Ok(rx.recv().expect("Failed to receive result from custom runtime"))
        }
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

/// Runs the given closure on a thread where blocking is acceptable.
///
/// It works similar to [`spawn_blocking()`] but doesn't return a
/// [`Future`] and is meant to be used for background tasks.
///
/// # Errors
///
/// See [`SpawnBlockingError`] for details.
#[allow(unused_variables)]
pub fn spawn_blocking_background<F>(runtime: &Runtime, f: F) -> Result<(), SpawnBlockingError>
where
    F: FnOnce() + Send + 'static,
{
    match runtime {
        #[cfg(feature = "tokio_1")]
        Runtime::Tokio1 => {
            drop(tokio_1::task::spawn_blocking(f));
            Ok(())
        }
        #[cfg(feature = "async-std_1")]
        #[allow(deprecated)]
        Runtime::AsyncStd1 => {
            drop(async_std_1::task::spawn_blocking(f));
            Ok(())
        }
        #[cfg(feature = "smol_2")]
        Runtime::Smol2 => {
            drop(smol_2_blocking::unblock(f));
            Ok(())
        }
        #[cfg(feature = "custom")]
        Runtime::Custom(rt) => {
            drop(rt.spawn_blocking(Box::new(f)));
            Ok(())
        }
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

/// Error of spawning a task on a thread where blocking is acceptable.
#[derive(Debug)]
pub enum SpawnBlockingError {
    /// Spawned task has panicked.
    Panic(Box<dyn Any + Send + 'static>),

    /// Spawned task has been cancelled.
    Cancelled,
}

impl fmt::Display for SpawnBlockingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Panic(p) => write!(f, "SpawnBlockingError: Panic: {:?}", p),
            Self::Cancelled => write!(f, "SpawnBlockingError: Cancelled"),
        }
    }
}

impl std::error::Error for SpawnBlockingError {}

#[cfg(all(test, feature = "tokio_1"))]
mod tests_with_tokio_1 {
    use super::*;

    #[tokio_1::test(crate = "tokio_1")]
    async fn test_spawning_blocking() {
        assert!(spawn_blocking(&Runtime::Tokio1, || 42).await.is_ok());
    }

    #[tokio_1::test(crate = "tokio_1")]
    async fn test_spawning_blocking_can_panic() {
        assert!(matches!(
            spawn_blocking(&Runtime::Tokio1, || {
                panic!("42");
            })
            .await,
            Err(SpawnBlockingError::Panic(_))
        ));
    }
}

#[cfg(all(test, feature = "custom", feature = "tokio_1"))]
mod tests_with_custom_runtime {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    struct TokioRuntime;

    impl CustomRuntime for TokioRuntime {
        fn timeout<'a>(
            &self,
            duration: Duration,
            future: Pin<Box<dyn Future<Output = ()> + 'a>>,
        ) -> Pin<Box<dyn Future<Output = Option<()>> + 'a>> {
            Box::pin(async move { tokio_1::time::timeout(duration, future).await.ok() })
        }

        fn spawn_blocking(
            &self,
            f: Box<dyn FnOnce() + Send>,
        ) -> Pin<Box<dyn Future<Output = Result<(), SpawnBlockingError>> + Send>>
        {
            Box::pin(async move {
                tokio_1::task::spawn_blocking(f).await.map_err(|error| {
                    if error.is_cancelled() {
                        SpawnBlockingError::Cancelled
                    } else {
                        SpawnBlockingError::Panic(error.into_panic())
                    }
                })
            })
        }
    }

    fn runtime() -> Runtime {
        Runtime::Custom(Arc::new(TokioRuntime))
    }

    #[tokio_1::test(crate = "tokio_1")]
    async fn test_spawning_blocking() {
        assert_eq!(spawn_blocking(&runtime(), || 42).await.unwrap(), 42);
    }

    #[tokio_1::test(crate = "tokio_1")]
    async fn test_spawning_blocking_can_panic() {
        assert!(matches!(
            spawn_blocking(&runtime(), || panic!("42")).await,
            Err(SpawnBlockingError::Panic(_))
        ));
    }

    #[tokio_1::test(crate = "tokio_1")]
    async fn test_timeout() {
        assert_eq!(
            timeout(&runtime(), Duration::from_secs(1), async { 42 }).await,
            Some(42)
        );
    }

    #[tokio_1::test(crate = "tokio_1")]
    async fn test_timeout_expires() {
        assert_eq!(
            timeout(
                &runtime(),
                Duration::from_millis(1),
                std::future::pending::<()>(),
            )
            .await,
            None
        );
    }
}
