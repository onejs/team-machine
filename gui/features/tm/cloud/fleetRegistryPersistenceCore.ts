import {
  parseFleetMembershipSnapshot,
  type FleetMembershipSnapshotV1,
  type FleetRegistryPersistence,
} from "./fleetRegistry";

export type FleetRegistryStorageHost = {
  getItem(key: string): Promise<string | null>;
  setItem(key: string, value: string): Promise<void>;
};

export function createFleetRegistryPersistence(options: {
  readonly key: string;
  readonly host: FleetRegistryStorageHost;
}): FleetRegistryPersistence {
  let operationChain = Promise.resolve();
  const serialized = <T>(operation: () => Promise<T>): Promise<T> => {
    const result = operationChain.then(operation, operation);
    operationChain = result.then(
      () => undefined,
      () => undefined,
    );
    return result;
  };
  return Object.freeze({
    load: () =>
      serialized(async () => {
        const value = await options.host.getItem(options.key);
        if (value === null) return null;
        try {
          return JSON.parse(value) as unknown;
        } catch {
          throw new Error("invalid persisted fleet membership");
        }
      }),
    compareAndSet: (expectedRevision: number | null, next: FleetMembershipSnapshotV1) =>
      serialized(async () => {
        const value = await options.host.getItem(options.key);
        let currentRevision: number | null = null;
        if (value !== null) {
          let parsed: unknown;
          try {
            parsed = JSON.parse(value);
          } catch {
            throw new Error("invalid persisted fleet membership");
          }
          currentRevision = parseFleetMembershipSnapshot(parsed).revision;
        }
        if (currentRevision !== expectedRevision) return false;
        await options.host.setItem(
          options.key,
          JSON.stringify(next satisfies FleetMembershipSnapshotV1),
        );
        return true;
      }),
  });
}
