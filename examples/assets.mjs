// JavaScript producer using only Node's built-in modules.
import { writeSync } from "node:fs";
import { setTimeout as sleep } from "node:timers/promises";

let fd = process.env.CLX_PROTOCOL_VERSION === "1"
  ? process.env.CLX_PROGRESS_FD : undefined;

function emit(event, fields) {
  if (fd === undefined) return;
  const line = Buffer.from(JSON.stringify({ event, id: "js", ...fields }) + "\n");
  if (line.length > 512) throw new Error("record too long");
  try {
    writeSync(Number(fd), line);
  } catch (error) {
    if (error.code !== "EPIPE") throw error;
    fd = undefined;
  }
}

emit("start", { parent: process.env.CLX_PARENT_ID, label: "JS assets", unit: "files" });
for (let done = 0; done <= 20; done++) {
  emit("progress", { done, total: 20, unit: "files" });
  if (done === 8) console.error("assets: rebuilt shared styles");
  await sleep(90);
}
emit("finish", { outcome: "success" });
