export function createFleetRegistryPersistence(
  _networkID: string,
  _adminMachineID: string,
): never {
  throw new Error("secure fleet membership storage is unavailable on this platform");
}
