//! The optional Host password, hashed at rest (issue #56).
//!
//! Only an argon2id hash is ever stored — a PHC string in the settings file
//! (`docs/spec.md`, "Lifecycle and settings": "password hash or none"). Nothing
//! observable returns the hash or a plaintext password: the control face only
//! sets and clears the password, and the network face only answers whether a
//! password is required and whether a presented one is correct.
//!
//! Verification is memory-hard and slow on purpose, so the network routes run
//! it off the async worker (`tokio::task::spawn_blocking`), never inside a
//! request future. Hashing a new password happens on the control face, which is
//! synchronous and not the runtime.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;

/// Hashes `password` with argon2id and a fresh random salt, returning the PHC
/// string the settings store keeps. The plaintext is not retained anywhere.
pub(crate) fn hash(password: &str) -> String {
    // A 128-bit salt from the OS CSPRNG, encoded the way a PHC salt is. The
    // `getrandom` crate is already the Host's CSPRNG (issue #77), so no extra
    // random-number dependency is needed.
    let mut salt_bytes = [0u8; 16];
    getrandom::fill(&mut salt_bytes).expect("the OS CSPRNG is available");
    let salt = SaltString::encode_b64(&salt_bytes).expect("a 16-byte salt encodes as a PHC salt");
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .expect("hashing with a fresh salt and the default parameters cannot fail")
        .to_string()
}

/// Whether `presented` matches the stored argon2id `hash`. A corrupt or
/// unrecognized stored hash fails closed: nobody is admitted.
pub(crate) fn verify(hash: &str, presented: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(presented.as_bytes(), &parsed)
        .is_ok()
}
