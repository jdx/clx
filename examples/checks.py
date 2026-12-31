"""Python producer using only the standard library."""
import json
import os
import time


fd = os.getenv("CLX_PROGRESS_FD") if os.getenv("CLX_PROTOCOL_VERSION") == "1" else None

def emit(event, **fields):
    global fd
    if fd is None:
        return
    record = {"event": event, "id": "python", **fields}
    line = (json.dumps(record) + "\n").encode()
    assert len(line) <= 512
    try:
        os.write(int(fd), line)
    except BrokenPipeError:
        fd = None


emit("start", parent=os.getenv("CLX_PARENT_ID"), label="Python tests", total=24, unit="tests")
for _ in range(24):
    time.sleep(0.11)
    emit("advance")
emit("finish", outcome="success")
