//! Moving bytes both ways between two connections with fixed buffers, an idle limit (no byte in
//! either direction for that long ends both), an optional deadline and an optional byte budget
//! shared by every connection of one page.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

/// Bytes read at a time in each direction.
pub const BUFFER: usize = 16 * 1024;

/// Why a pipe ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeEnd {
    /// One side closed (or failed).
    Closed,
    /// Nothing moved for the idle limit.
    Idle,
    /// The deadline passed.
    Deadline,
    /// The byte budget ran out.
    Budget,
}

/// A byte budget several pipes draw on.
#[derive(Debug)]
pub struct Budget {
    used: AtomicU64,
    max: u64,
}

impl Budget {
    pub fn new(max: u64) -> Arc<Budget> {
        Arc::new(Budget {
            used: AtomicU64::new(0),
            max,
        })
    }

    /// Takes `n` bytes; false once the total is past the budget.
    pub fn take(&self, n: u64) -> bool {
        self.used.fetch_add(n, Ordering::Relaxed).saturating_add(n) <= self.max
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }
}

/// The limits of one pipe.
#[derive(Debug, Clone)]
pub struct PipeLimits {
    pub idle: Duration,
    pub deadline: Option<Instant>,
    pub budget: Option<Arc<Budget>>,
}

/// Copies `a` to `b` and `b` to `a` until either side closes or a limit is hit, then returns.
/// Both connections are dropped by the caller.
pub async fn pipe<A, B>(a: A, b: B, limits: PipeLimits) -> PipeEnd
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let (mut ar, mut aw) = tokio::io::split(a);
    let (mut br, mut bw) = tokio::io::split(b);
    let mut buf_a = vec![0u8; BUFFER];
    let mut buf_b = vec![0u8; BUFFER];
    let deadline = limits.deadline;
    let sleep_until = |at: Option<Instant>| async move {
        match at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    };
    loop {
        let idle = tokio::time::sleep(limits.idle);
        let moved = tokio::select! {
            r = ar.read(&mut buf_a) => match r {
                Ok(0) | Err(_) => return PipeEnd::Closed,
                Ok(n) => (n, true),
            },
            r = br.read(&mut buf_b) => match r {
                Ok(0) | Err(_) => return PipeEnd::Closed,
                Ok(n) => (n, false),
            },
            () = idle => return PipeEnd::Idle,
            () = sleep_until(deadline) => return PipeEnd::Deadline,
        };
        let (n, from_a) = moved;
        if let Some(budget) = &limits.budget
            && !budget.take(n as u64)
        {
            return PipeEnd::Budget;
        }
        // A write that stalls (the other side stopped reading) counts as idle too.
        let write = async {
            if from_a {
                bw.write_all(&buf_a[..n]).await
            } else {
                aw.write_all(&buf_b[..n]).await
            }
        };
        tokio::select! {
            r = write => if r.is_err() { return PipeEnd::Closed },
            () = tokio::time::sleep(limits.idle) => return PipeEnd::Idle,
            () = sleep_until(deadline) => return PipeEnd::Deadline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> PipeLimits {
        PipeLimits {
            idle: Duration::from_secs(5),
            deadline: None,
            budget: None,
        }
    }

    #[tokio::test]
    async fn bytes_flow_both_ways_until_one_side_closes() {
        let (mut c, a) = tokio::io::duplex(1024);
        let (b, mut s) = tokio::io::duplex(1024);
        let p = tokio::spawn(pipe(a, b, limits()));
        c.write_all(b"ping").await.unwrap();
        let mut got = [0u8; 4];
        s.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"ping");
        s.write_all(b"pong").await.unwrap();
        c.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"pong");
        drop(s);
        assert_eq!(p.await.unwrap(), PipeEnd::Closed);
    }

    #[tokio::test]
    async fn an_idle_pipe_ends() {
        let (_c, a) = tokio::io::duplex(1024);
        let (b, _s) = tokio::io::duplex(1024);
        let l = PipeLimits {
            idle: Duration::from_millis(50),
            ..limits()
        };
        assert_eq!(pipe(a, b, l).await, PipeEnd::Idle);
    }

    #[tokio::test]
    async fn a_deadline_ends_a_busy_pipe() {
        let (mut c, a) = tokio::io::duplex(1 << 20);
        let (b, mut s) = tokio::io::duplex(1 << 20);
        let l = PipeLimits {
            deadline: Some(Instant::now() + Duration::from_millis(100)),
            ..limits()
        };
        let feeder = tokio::spawn(async move {
            loop {
                if c.write_all(&[0u8; 100]).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let drain = tokio::spawn(async move {
            let mut sink = vec![0u8; 4096];
            while s.read(&mut sink).await.is_ok_and(|n| n > 0) {}
        });
        assert_eq!(pipe(a, b, l).await, PipeEnd::Deadline);
        feeder.abort();
        drain.abort();
    }

    #[tokio::test]
    async fn the_budget_is_shared_and_ends_the_pipe() {
        let budget = Budget::new(10_000);
        let (mut c, a) = tokio::io::duplex(1 << 20);
        let (b, mut s) = tokio::io::duplex(1 << 20);
        let l = PipeLimits {
            budget: Some(budget.clone()),
            ..limits()
        };
        let drain = tokio::spawn(async move {
            let mut sink = vec![0u8; 4096];
            while s.read(&mut sink).await.is_ok_and(|n| n > 0) {}
        });
        let feeder = tokio::spawn(async move {
            for _ in 0..100 {
                if c.write_all(&[1u8; 1000]).await.is_err() {
                    return;
                }
            }
        });
        assert_eq!(pipe(a, b, l).await, PipeEnd::Budget);
        assert!(budget.used() > 10_000);
        assert!(!budget.take(1));
        feeder.abort();
        drain.abort();
    }
}
