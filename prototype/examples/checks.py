"""Python producer using only the standard library."""
import json
import os
import time


def emit(event, **fields):
    if os.getenv("CLX_PROTOCOL_VERSION") != "1":
        return
    record = {"event": event, "id": "python", **fields}
    line = (json.dumps(record) + "\n").encode()
    assert len(line) <= 512
    os.write(int(os.environ["CLX_PROGRESS_FD"]), line)


emit("start", parent=os.getenv("CLX_PARENT_ID"), label="Python tests", total=24, unit="tests")
for _ in range(24):
    time.sleep(0.11)
    emit("advance")
emit("finish", outcome="success")
