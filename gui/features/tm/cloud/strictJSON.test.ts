import { expect, test } from "bun:test";

import { parseStrictJSON } from "./strictJSON";

test("a duplicate member name is rejected, which a reviver cannot do", () => {
  // the reason this file exists: JSON.parse resolves duplicates last-wins, and
  // a reviver runs after the collapse so it sees the key once. The previous
  // reviver-based attempt could never have worked.
  expect(JSON.parse('{"a":1,"a":2}')).toEqual({ a: 2 });
  expect(() => parseStrictJSON('{"a":1,"a":2}')).toThrow(/duplicate member/);
});

test("duplicates are caught at any depth, not just the top level", () => {
  for (const document of [
    '{"outer":{"a":1,"a":2}}',
    '{"list":[{"a":1,"a":2}]}',
    '{"deep":{"x":{"y":{"status":200,"status":403}}}}',
  ]) {
    expect(() => parseStrictJSON(document)).toThrow(/duplicate member/);
  }
});

test("escaped-equivalent member names are duplicates", () => {
  for (const document of [
    '{"a":1,"\\u0061":2}',
    '{"é":1,"\\u00e9":2}',
    '{"a/b":1,"a\\/b":2}',
  ]) {
    expect(() => parseStrictJSON(document)).toThrow(/duplicate member/);
  }
});

test("the same name in sibling objects is fine", () => {
  // each object is its own scope; only a repeat WITHIN one object is a duplicate.
  expect(parseStrictJSON('{"a":{"v":1},"b":{"v":2}}')).toEqual({ a: { v: 1 }, b: { v: 2 } });
  expect(parseStrictJSON('{"list":[{"v":1},{"v":2}]}')).toEqual({ list: [{ v: 1 }, { v: 2 }] });
});

test("a member name appearing inside a string value is not a member", () => {
  // the scanner must not mistake string CONTENT for structure.
  expect(parseStrictJSON('{"a":"a","b":"\\"a\\": 1"}')).toEqual({ a: "a", b: '"a": 1' });
  expect(parseStrictJSON('{"text":"{\\"dup\\":1,\\"dup\\":2}"}')).toEqual({
    text: '{"dup":1,"dup":2}',
  });
});

test("escapes inside strings do not end them early", () => {
  expect(parseStrictJSON('{"a":"back\\\\slash","b":2}')).toEqual({ a: "back\\slash", b: 2 });
  // a trailing backslash before the closing quote must not swallow it
  expect(parseStrictJSON('{"a":"ends with \\\\"}')).toEqual({ a: "ends with \\" });
});

test("ordinary documents still parse", () => {
  expect(parseStrictJSON('{"version":1,"status":200,"headers":{"content-type":"text/plain"}}')).toEqual(
    { version: 1, status: 200, headers: { "content-type": "text/plain" } },
  );
  expect(parseStrictJSON("[]")).toEqual([]);
  expect(parseStrictJSON('"plain"')).toBe("plain");
});

test("malformed documents still fail", () => {
  for (const bad of ['{"a":1', '{"a":}', "{", '{"unterminated": "']) {
    expect(() => parseStrictJSON(bad)).toThrow();
  }
});
