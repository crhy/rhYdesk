# KeystoreVault is reached only through JNI: the Rust bridge
# (crates/rhydesk-ffi/src/keystore.rs) looks the class up by name, so R8 sees
# no Java-side reference and strips it from release builds. Keep the class and
# its members so the seal/unseal calls resolve.
-keep class dev.rhydesk.rhydesk.KeystoreVault { *; }