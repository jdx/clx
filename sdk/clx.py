"""Dependency-free CLX/1 producer. Supply only public labels and details."""
import itertools
import json
import os
import queue
import stat
import threading
from contextlib import contextmanager
from contextvars import ContextVar

_next = itertools.count()
_current = ContextVar("clx_parent", default=None)


# Readiness is only a hint when multiple processes share the pipe. Use
# one bounded writer for blocking pipes without changing shared FD flags.
class _Writer:
    def __init__(self):
        self.lock = threading.Lock()
        self.pending = queue.Queue(maxsize=32)
        self.started = False
        self.stalled = False

    def deliver(self, fd, data, record):
        if self.stalled:
            return False
        with self.lock:
            if not self.started:
                threading.Thread(target=self._run, daemon=True).start()
                self.started = True
        ack = queue.Queue(maxsize=1)
        copy = os.dup(fd)
        try:
            self.pending.put_nowait((copy, data, record, ack))
        except queue.Full:
            os.close(copy)
            return False
        try:
            return ack.get(timeout=0.05)
        except queue.Empty:
            # A late start no longer has a caller to finish it.
            try:
                ack.put_nowait(None)
            except queue.Full:
                return ack.get_nowait()
            self.stalled = True
            return False

    def _run(self):
        while True:
            fd, data, record, ack = self.pending.get()
            try:
                try:
                    sent = os.write(fd, data) == len(data)
                except OSError:
                    sent = False
                try:
                    ack.put_nowait(sent)
                except queue.Full:
                    if sent and record["event"] == "start":
                        end = dict(event="finish", id=record["id"], outcome="failure", result="cancelled")
                        os.write(fd, (json.dumps(end) + "\n").encode())
            except OSError:
                pass
            finally:
                os.close(fd)


def _reset_writer():
    global _writer
    _writer = _Writer()


_reset_writer()
if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_reset_writer)


def _send(record):
    if os.getenv("CLX_PROTOCOL_VERSION") != "1" or os.getenv("CLX_NO_PROGRESS", "").lower() in ("1", "true"):
        return False
    try:
        data = (json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n").encode()
        if len(data) > 512:
            return False
        if os.name == "nt":
            slot = os.environ["CLX_PROGRESS_SLOT"]
            if len(slot) != 32 or any(c not in "0123456789abcdef" for c in slot):
                return False
            fd = os.open(r"\\.\mailslot\clx-" + slot, os.O_WRONLY | os.O_BINARY)
            try:
                return os.write(fd, data) == len(data)
            finally:
                os.close(fd)
        fd = int(os.environ["CLX_PROGRESS_FD"])
        if fd < 3 or not stat.S_ISFIFO(os.fstat(fd).st_mode):
            return False
        if os.get_blocking(fd):
            return _writer.deliver(fd, data, record)
        return os.write(fd, data) == len(data)
    except (OSError, RuntimeError, KeyError, ValueError, TypeError, OverflowError):
        return False


class Activity:
    def __init__(self):
        self.id = f"py.{os.getpid()}.{next(_next)}"
        self.active = False

    def _event(self, event, **fields):
        if self.active:
            _send(dict(event=event, id=self.id, **fields))

    def advance(self, by=1):
        self._event("advance", by=by)

    def progress(self, done, total, unit="items"):
        self._event("progress", done=done, total=total, unit=unit)

    def message(self, message, **metrics):
        self._event("message", message=message, metrics=metrics)

    def blocked(self, kind="question"):
        self._event("blocked", kind=kind)

    def waiting(self, other):
        self._event("waiting", on=other.id)

    def resume(self):
        self._event("resume")


@contextmanager
def activity(label, total=None, unit="items"):
    job = Activity()
    parent = _current.get() or os.getenv("CLX_PARENT_ID", "root")
    count = {} if total is None else dict(total=total, unit=unit)
    job.active = _send(dict(event="start", id=job.id, parent=parent, label=label, **count))
    token = _current.set(job.id if job.active else parent)
    outcome = "failure"
    try:
        yield job
        outcome = "success"
    finally:
        _current.reset(token)
        job._event("finish", outcome=outcome)
        job.active = False
