//! Named pipes (FIFOs): which pipe an `open` of a FIFO node attaches to, and
//! when that `open` may return. The rules from POSIX `open(2)` on a FIFO:
//!
//! - a reader blocks until a writer has it open, and a writer until a reader
//!   has;
//! - with `O_NONBLOCK` a reader returns at once, and a writer with no reader
//!   fails `ENXIO`;
//! - every reader and writer that meet share one pipe.
//!
//! A *session* is one pipe from [`crate::PipeTable`]. Until both ends have an
//! opener the session is **anchored**: the table keeps one read and one write
//! reference of its own, so an opener waiting alone keeps the buffer alive and a
//! reader does not see end-of-file before any writer came. When both ends have
//! one, the anchors are dropped and the pipe's own counts rule, as for `pipe2`.
//!
//! The caller (the kernel's FIFO table) owns the lock, the pipe operations and
//! the waiting; this module decides.
//!
//! Pinned divergences from Linux, both rare for a FIFO:
//! - an `O_NONBLOCK` reader that opens before any writer reads `EAGAIN`, not 0
//!   (end-of-file), until a writer comes: the anchor is a writer;
//! - an opener arriving when one end of a live session has all closed (the last
//!   writer gone, a reader still holding its end) starts a new session rather
//!   than rejoining that pipe. The old reader drains and sees end-of-file.

/// Which end an `open` asks for. `O_RDWR` on a FIFO is refused by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Read,
    Write,
}

/// A session as the decision sees it: whether the table still anchors it, and
/// the pipe's reference counts `(readers, writers)`, anchors included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub anchored: bool,
    pub readers: u32,
    pub writers: u32,
}

impl Session {
    /// Openers' references: the counts without the table's anchors.
    #[must_use]
    pub const fn openers(self) -> (u32, u32) {
        if self.anchored {
            (self.readers.saturating_sub(1), self.writers.saturating_sub(1))
        } else {
            (self.readers, self.writers)
        }
    }
}

/// Join this session, or start a new one.
///
/// Join one still waiting for its other end, or a live one with both ends still
/// open. A live session missing an end
/// has already given its readers end-of-file (or its writers `EPIPE`), so it is
/// not rejoined; see the module docs.
#[must_use]
pub const fn joins(session: Session, _side: Side) -> bool {
    session.anchored || (session.readers > 0 && session.writers > 0)
}

/// After an opener's reference is added: both ends have an opener, so the
/// anchors go.
#[must_use]
pub const fn establishes(session: Session) -> bool {
    let (r, w) = session.openers();
    session.anchored && r > 0 && w > 0
}

/// What an opener does once attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Return the descriptor.
    Ready,
    /// Block until the session is established (or a signal).
    Wait,
    /// Drop the reference just added and fail `ENXIO`: a nonblocking writer
    /// with no reader.
    NoReader,
}

/// The rule for an opener on `side`, attached, after [`establishes`] was applied.
#[must_use]
pub const fn next(session: Session, side: Side, nonblock: bool) -> Next {
    if !session.anchored {
        return Next::Ready;
    }
    match (side, nonblock) {
        (Side::Read, true) => Next::Ready,
        (Side::Write, true) => Next::NoReader,
        (_, false) => Next::Wait,
    }
}

/// No opener is left on an anchored session.
///
/// Asked after an opener left without completing (`ENXIO`, a signal) and its
/// reference is gone: the table then drops the anchors, which frees the pipe,
/// and forgets the session.
#[must_use]
pub const fn abandoned(session: Session) -> bool {
    let (r, w) = session.openers();
    session.anchored && r == 0 && w == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(anchored: bool, readers: u32, writers: u32) -> Session {
        Session { anchored, readers, writers }
    }

    /// The common path: `bt play - < fifo` opens first and waits; mpv opens
    /// the write end; both return and share one pipe whose counts are theirs.
    #[test]
    fn a_reader_waits_for_a_writer_then_both_go() {
        // Fresh session: the anchors only.
        let fresh = s(true, 1, 1);
        assert!(joins(fresh, Side::Read));
        let reader_in = s(true, 2, 1);
        assert!(!establishes(reader_in));
        assert_eq!(next(reader_in, Side::Read, false), Next::Wait);

        assert!(joins(reader_in, Side::Write));
        let writer_in = s(true, 2, 2);
        assert!(establishes(writer_in));
        // Anchors dropped: the pipe now counts one of each.
        let live = s(false, 1, 1);
        assert_eq!(next(live, Side::Write, false), Next::Ready);
        assert_eq!(next(live, Side::Read, false), Next::Ready);
    }

    #[test]
    fn a_writer_waits_for_a_reader_too() {
        let writer_in = s(true, 1, 2);
        assert!(!establishes(writer_in));
        assert_eq!(next(writer_in, Side::Write, false), Next::Wait);
        assert!(establishes(s(true, 2, 2)));
    }

    #[test]
    fn nonblocking_opens() {
        // A reader alone returns at once.
        assert_eq!(next(s(true, 2, 1), Side::Read, true), Next::Ready);
        // A writer alone fails ENXIO; once its reference is dropped the
        // session has no opener and is abandoned.
        assert_eq!(next(s(true, 1, 2), Side::Write, true), Next::NoReader);
        assert!(abandoned(s(true, 1, 1)));
        // With a reader waiting, a nonblocking writer establishes and goes.
        assert!(establishes(s(true, 2, 2)));
        assert_eq!(next(s(false, 1, 1), Side::Write, true), Next::Ready);
    }

    #[test]
    fn more_openers_join_a_live_session() {
        let live = s(false, 1, 1);
        assert!(joins(live, Side::Read));
        assert!(joins(live, Side::Write));
        assert!(!establishes(s(false, 2, 1)), "a live session has no anchors to drop");
    }

    /// The pinned divergence: the last writer left, a reader still holds its
    /// end; a new writer does not rejoin it but starts a session of its own.
    #[test]
    fn a_half_closed_session_is_not_rejoined() {
        let writers_gone = s(false, 1, 0);
        assert!(!joins(writers_gone, Side::Write));
        assert!(!joins(writers_gone, Side::Read));
        let readers_gone = s(false, 0, 2);
        assert!(!joins(readers_gone, Side::Read));
        assert!(!joins(readers_gone, Side::Write));
    }

    #[test]
    fn a_waiter_interrupted_alone_abandons_the_session() {
        assert!(abandoned(s(true, 1, 1)));
        assert!(!abandoned(s(true, 2, 1)), "another reader still waits");
        assert!(!abandoned(s(false, 0, 0)), "a live session frees itself through its counts");
    }
}
