import { expect, mock, test } from "bun:test";

mock.module("herdr", () => ({ appHome: () => "", checking: () => false, exec: () => {} }));
const { Client } = await import("../mods/sql/transport.js");
const bytes = text => new TextEncoder().encode(text);

test("a native read timeout preserves a partial frame and the connection", async () => {
  const client = new Client();
  const parts = [bytes('{"value":"'), new Error("socket read failed: timed out"), bytes('🍋"}\n{"value":2}\n')];
  client.socket = { read: async () => {
    const part = parts.shift();
    if (part instanceof Error) throw part;
    return part;
  } };
  expect(await client.readFrame(true)).toEqual({ value: "🍋" });
  expect(await client.readFrame(true)).toEqual({ value: 2 });
  expect(client.closed).toBe(false);
  expect(client.length).toBe(0);
});

test("EOF and non-timeout errors still fail", async () => {
  const client = new Client();
  client.socket = { read: async () => null };
  await expect(client.readFrame(true)).rejects.toThrow("SQL helper disconnected");
  client.socket = { read: async () => { throw new Error("socket read failed: connection reset"); } };
  await expect(client.readFrame(true)).rejects.toThrow("connection reset");
  client.socket = { read: async () => { throw new Error("socket read failed: timed out"); } };
  await expect(client.readFrame()).rejects.toThrow("timed out");
});

test("large UTF-8 frames fit the host native write limit without splitting surrogate pairs", async () => {
  const client = new Client();
  const parts = [];
  client.socket = { write: async text => {
    expect(bytes(text).length).toBeLessThanOrEqual(1024 * 1024);
    parts.push(bytes(text));
  } };
  const frame = '{"value":"' + "a".repeat(256 * 1024 - 11) + "🍋".repeat(400000) + '"}\n';
  await client.writeFrame(frame);
  expect(parts.length).toBeGreaterThan(1);
  expect(new TextDecoder().decode(Buffer.concat(parts))).toBe(frame);
});
