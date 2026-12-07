import { isAbortError } from "../tm/storeRuntime";

function assert(condition: unknown, message: string) {
  if (!condition) throw new Error(message);
}

assert(
  isAbortError({ name: "AbortError" }) === true,
  "AbortError must be recognized as abort",
);
assert(
  isAbortError({ name: "CanceledError" }) === true,
  "CanceledError must be recognized as abort",
);
assert(
  isAbortError({ code: "ERR_CANCELED" }) === true,
  "ERR_CANCELED must be recognized as abort",
);
assert(
  isAbortError(new Error("Fetch request has been canceled (at Expo/NativeResponse.swift:63)")) === true,
  "Expo FetchRequestCanceled must be recognized as abort",
);
assert(
  isAbortError(new Error("The user aborted a request.")) === true,
  "user aborted request message must be recognized as abort",
);
assert(
  isAbortError(new Error("502 route_unavailable")) === false,
  "ordinary 502 error must not be recognized as abort",
);

console.log("sessionChangesRefresh.test passed");
