export const concurrentStoreUpdates =
  Reflect.get(globalThis, '__oneConcurrentStoreUpdates') === true
