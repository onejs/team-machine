# Local multipart parser repair

Source: multer 3.1.0 from crates.io, MIT license retained in LICENSE.
The Cargo.lock registry checksum before replacement is
83e87776546dc87511aa5ee218730c92b666d7264ab6ed41f9d215af9cd5224b.

Use the standard-library Mutex instead of spin 0.9.8, which is yanked and blocks
fresh dependency resolution. The parser only tries to acquire its lock while
polling; retain try_lock and the existing LockFailure error on contention.
Remove the redundant debug-only lock probes; the actual try_lock handles the
same failure without a second acquisition or a debug-only panic.
A poisoned standard mutex also returns LockFailure rather than exposing state
from an unwound parser. No guard is held across an await or Poll::Pending.

Only field.rs and multipart.rs change at runtime. The manifest removes spin,
upstream development dependencies and example targets, and disables publishing.
The build script declares its existing nightly cfg for modern rustc linting.
Normalize trailing whitespace in the upstream README.
The other upstream source, features and license remain.
This is a local repair, not an upstream release or a claim of an exploitable
spin vulnerability. Keep version 3.1.0 for provenance and compare future upstream
changes before replacing this source.
