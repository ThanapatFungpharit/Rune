//! OBS upload bodies that report how much of them has been sent.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};

use crate::error::Error;

/// Called with the bytes sent so far and the total.
pub(crate) type ProgressFn = Box<dyn Fn(u64, u64) + Send + Sync>;

/// Bytes handed to the connection at a time.
const PIECE: usize = 64 * 1024;

/// Adds up the uploads that make one message (file, preview, hashes).
pub(crate) struct Meter {
    sent: AtomicU64,
    total: u64,
    report: Option<ProgressFn>,
}

impl Meter {
    pub(crate) fn new(total: usize, report: Option<ProgressFn>) -> Arc<Self> {
        Arc::new(Meter {
            sent: AtomicU64::new(0),
            total: total as u64,
            report,
        })
    }

    fn add(&self, n: u64) {
        let sent = self.sent.fetch_add(n, Relaxed) + n;
        if let Some(report) = &self.report {
            // A refused request may still be sending while its retry runs.
            report(sent.min(self.total), self.total);
        }
    }
}

/// One object to POST, kept so that it can be sent again with a new token.
pub(crate) struct ObsPost {
    data: Bytes,
    /// The `X-Obs-Params` header.
    pub(crate) params: String,
    meter: Arc<Meter>,
    /// This object's share of `meter.sent`.
    counted: Arc<AtomicU64>,
}

impl ObsPost {
    pub(crate) fn new(data: Bytes, params: String, meter: Arc<Meter>) -> Self {
        ObsPost {
            data,
            params,
            meter,
            counted: Arc::default(),
        }
    }

    /// The request body, from the start: what an earlier attempt sent no longer counts.
    pub(crate) fn body(&self) -> reqwest::Body {
        self.meter.sent.fetch_sub(self.counted.swap(0, Relaxed), Relaxed);
        reqwest::Body::wrap(MeteredBody {
            left: self.data.clone(),
            meter: self.meter.clone(),
            counted: self.counted.clone(),
        })
    }
}

/// A body of known length (so it is sent with `Content-Length`, as OBS gets
/// from the extension), counted as the connection takes it.
struct MeteredBody {
    left: Bytes,
    meter: Arc<Meter>,
    counted: Arc<AtomicU64>,
}

impl Body for MeteredBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.left.is_empty() {
            return Poll::Ready(None);
        }
        let n = self.left.len().min(PIECE);
        let piece = self.left.split_to(n);
        // `sent` first: `body` subtracts `counted` from it.
        self.meter.add(n as u64);
        self.counted.fetch_add(n as u64, Relaxed);
        Poll::Ready(Some(Ok(Frame::data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        self.left.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left.len() as u64)
    }
}

/// A streamed body cannot be replayed to a redirect's target, so reqwest hands
/// the redirect back: that upload did not happen.
pub(crate) fn redirected(url: &str, status: u16) -> Error {
    Error::Protocol(format!(
        "OBS redirected the upload to {} (HTTP {status})",
        url.split('?').next().unwrap_or(url)
    ))
}
