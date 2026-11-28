import net from "net";
import { appHome, checking, exec } from "herdr";

const LIMIT = 4 * 1024 * 1024;

function encode(value) {
  const text = JSON.stringify(value) + "\n";
  let bytes = 0;
  for (const ch of text) {
    const n = ch.codePointAt(0);
    bytes += n < 128 ? 1 : n < 2048 ? 2 : n < 65536 ? 3 : 4;
  }
  if (bytes > LIMIT) throw new Error("Request exceeds 4 MiB; SQL was not executed");
  return text;
}

function decode(bytes) {
  if (typeof TextDecoder !== "undefined") return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  const chunks = [];
  for (let i = 0; i < bytes.length; i += 8192) {
    let encoded = "";
    for (const byte of bytes.subarray(i, i + 8192)) encoded += "%" + byte.toString(16).padStart(2, "0");
    chunks.push(encoded);
  }
  return decodeURIComponent(chunks.join(""));
}

export class Client {
  constructor(onDisconnect) {
    this.onDisconnect = onDisconnect;
    this.pending = new Map();
    this.nextId = 0;
    this.writes = Promise.resolve();
    this.closed = false;
    this.buffer = new Uint8Array(LIMIT);
    this.length = 0;
  }

  async readFrame(allowIdle = false) {
    while (true) {
      if (this.chunk && this.offset < this.chunk.length) {
        const end = this.chunk.indexOf(10, this.offset);
        const stop = end < 0 ? this.chunk.length : end;
        const length = stop - this.offset;
        if (this.length + length + 1 > LIMIT) throw new Error("Oversized response frame");
        this.buffer.set(this.chunk.subarray(this.offset, stop), this.length);
        this.length += length;
        this.offset = stop + (end >= 0 ? 1 : 0);
        if (end >= 0) {
          const value = JSON.parse(decode(this.buffer.subarray(0, this.length)));
          this.length = 0;
          return value;
        }
      }
      try {
        this.chunk = await this.socket.read(65536);
      } catch (error) {
        // gpui-shell imposes a read timeout even on a healthy idle socket.
        if (allowIdle && !this.closed && /^socket read failed: (timed out|operation timed out|resource temporarily unavailable)(?:$| \(os error \d+\)$)/i.test(error?.message || "")) continue;
        throw error;
      }
      this.offset = 0;
      if (!this.chunk?.length) throw new Error("SQL helper disconnected");
    }
  }

  async writeFrame(data) {
    // The host limits each native write to 1 MiB, not each protocol frame.
    for (let start = 0; start < data.length;) {
      let end = Math.min(data.length, start + 256 * 1024);
      if (end < data.length && data.charCodeAt(end - 1) >= 0xd800 && data.charCodeAt(end - 1) <= 0xdbff) end--;
      await this.socket.write(data.slice(start, end));
      start = end;
    }
  }

  async start() {
    if (checking() || this.closed) throw new Error("SQL helper is closed");
    const home = appHome();
    const data = home + "/data/sql";
    const result = await exec(data + "/venv/bin/python", [home + "/mods/sql/helper/server.py", "bootstrap", data], { timeout: 15000 });
    if (result.code !== 0) throw new Error(result.stderr || "SQL helper could not start");
    if (this.closed) throw new Error("SQL helper is closed");
    const { port, token } = JSON.parse(result.stdout);
    const socket = await net.connect("127.0.0.1", port);
    if (this.closed) { socket.close(); throw new Error("SQL helper is closed"); }
    this.socket = socket;
    await socket.write(encode({ token }));
    if (!(await this.readFrame()).ok) throw new Error("SQL helper authentication failed");
    this.receive();
  }

  async receive() {
    try {
      while (!this.closed) {
        const message = await this.readFrame(true);
        const pending = this.pending.get(message.id);
        if (!pending) continue;
        if (message.event === "result") pending.onResult?.(message.value);
        else {
          this.pending.delete(message.id);
          if (message.ok) pending.resolve(message.value);
          else pending.reject(new Error(message.error));
        }
      }
    } catch (error) { this.fail(error); }
  }

  request(op, args = {}, onResult) {
    const id = ++this.nextId;
    const promise = new Promise((resolve, reject) => {
      let data;
      try { data = encode({ id, op, args }); }
      catch (error) { reject(error); return; }
      if (this.closed) { reject(new Error("SQL helper disconnected; reconnect explicitly")); return; }
      this.pending.set(id, { resolve, reject, onResult });
      this.writes = this.writes.then(async () => {
        this.starting ??= this.start();
        await this.starting;
        if (this.closed) throw new Error("SQL helper closed");
        if (!this.pending.has(id)) return;
        await this.writeFrame(data);
      }).catch(error => this.fail(error));
    });
    promise.id = id;
    return promise;
  }

  expire(id, error) {
    const pending = this.pending.get(id);
    if (!pending) return;
    this.pending.delete(id);
    pending.reject(error);
  }

  fail(error) {
    if (this.closed) return;
    this.close(error);
    this.onDisconnect?.(error);
  }

  close(error = new Error("SQL helper closed")) {
    if (this.closed) return;
    this.closed = true;
    try { this.socket?.close(); } catch {}
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
  }
}
