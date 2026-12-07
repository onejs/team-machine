// Whether a Zero client exists at all, for the code that would touch it directly.
//
// ProvideZero is `disable`d in three ordinary situations — running on fixtures,
// before a server URL is known, and while a client is being re-minted — and in that
// window limesync's `zero` accessor THROWS on touch ("Zero instance not initialized").
// A throw from an effect is not a missing row, it is the error boundary taking the
// screen: the desktop fixture harness rendered "Something broke" instead of the app,
// which is what broke `shot` and the light-mode conformance run.
//
// Subscriptions do not need this — limesync's own useQuery handles a disabled client.
// It is for the imperative calls (preload, and anything else reaching for `zero`
// outside a hook), which have no such guard. Standalone module so the provider that
// sets it and the callers that read it never import each other.
let clientDisabled = true

export function setZeroClientDisabled(disabled: boolean): void {
  clientDisabled = disabled
}

export function zeroClientAvailable(): boolean {
  return !clientDisabled
}
