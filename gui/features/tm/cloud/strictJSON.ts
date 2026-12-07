// Strict JSON for anything a relay can rewrite.
//
// `JSON.parse` resolves duplicate member names last-wins, so a relay can append
// a second copy of a field and silently override what the sender wrote. A
// reviver cannot catch it: by the time the reviver runs the duplicate is
// already collapsed, and it sees the key exactly once. An earlier attempt here
// used a reviver and was structurally incapable of working.
//
// So duplicates are detected in the RAW TEXT, before any parsing, by walking
// the document and tracking member names per object scope.

export function parseStrictJSON(text: string): unknown {
  assertNoDuplicateMembers(text);
  return JSON.parse(text);
}

/**
 * Walks the raw document and throws if any object declares one member twice.
 *
 * Only strings and structure matter here, so this skips string contents
 * (respecting escapes) and tracks a key set per open object.
 */
export function assertNoDuplicateMembers(text: string): void {
  const scopes: Set<string>[] = [];
  let index = 0;

  const readString = (start: number): string => {
    // caller has consumed the opening quote. Keep walking the raw spelling so
    // escaped quotes do not terminate early, then let JSON.parse decode the
    // complete literal. Duplicate identity is the DECODED member name: `"a"`,
    // `"\u0061"` and `"a\/b"` are equivalent spellings where applicable.
    for (;;) {
      if (index >= text.length) throw new Error("unterminated string in JSON");
      const character = text[index];
      if (character === "\\") {
        // an escape consumes the next character, so a \" does not end the string
        index += 2;
        continue;
      }
      index += 1;
      if (character === '"') return JSON.parse(text.slice(start, index)) as string;
    }
  };

  while (index < text.length) {
    const character = text[index];
    if (character === '"') {
      const start = index;
      index += 1;
      const value = readString(start);
      // a string is a MEMBER NAME only if the next non-space character is ':'
      let lookahead = index;
      while (lookahead < text.length && /\s/.test(text[lookahead])) lookahead += 1;
      if (text[lookahead] === ":" && scopes.length > 0) {
        const scope = scopes[scopes.length - 1];
        if (scope.has(value)) {
          throw new Error("JSON document contains a duplicate member name");
        }
        scope.add(value);
      }
      continue;
    }
    if (character === "{") scopes.push(new Set());
    else if (character === "}") scopes.pop();
    index += 1;
  }
}
