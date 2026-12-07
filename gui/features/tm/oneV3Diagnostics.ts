declare global {
  var __oneV3InternalDiagnostics:
    | {
        mark(): boolean
        setMetadata?(metadata: Record<string, string>): void
        setDestination(url: string, headers: Record<string, string>): void
      }
    | undefined
}

export const oneV3Diagnostics = globalThis.__oneV3InternalDiagnostics
