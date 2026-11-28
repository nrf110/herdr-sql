import { expect, mock, test } from "bun:test";

let installed = "0.1.2";
mock.module("herdr", () => ({ appHome: () => "/test", readTextFile: async () => installed, exec:async()=>{throw Error("Unexpected exec");} }));
const { checkUpdate, newer, version } = await import("../mods/sql/updates.js");
const storage = () => {
  const data = new Map();
  return { getItem: k => data.get(k), setItem: (k,v) => data.set(k,v) };
};

test("stable versions compare numerically and never downgrade", () => {
  expect(newer("v0.10.0", "0.9.9")).toBe(true);
  expect(newer("0.1.2", "0.1.2")).toBe(false);
  expect(newer("0.1.1", "0.1.2")).toBe(false);
  expect(version("v1.0.0-rc.1")).toBeNull();
  expect(version("dev")).toBeNull();
});

test("automatic checks share a daily cache and manual checks bypass it", async () => {
  const cache = storage();
  let calls = 0;
  const request = async () => `v0.1.${++calls + 2}`;
  expect((await checkUpdate(false,cache,request)).latest).toBe("0.1.3");
  expect((await checkUpdate(false,cache,request)).latest).toBe("0.1.3");
  expect(calls).toBe(1);
  expect((await checkUpdate(true,cache,request)).latest).toBe("0.1.4");
  expect(calls).toBe(2);
});

test("failed checks report errors and source builds skip network", async () => {
  const cache = storage();
  const request = async () => { throw Error("GitHub returned HTTP 403"); };
  expect((await checkUpdate(true,cache,request)).error).toContain("403");
  installed = "dev";
  try { expect(await checkUpdate(true,cache,()=>{throw Error("Unexpected request");})).toEqual({installed:null,latest:null}); }
  finally { installed = "0.1.2"; }
});
