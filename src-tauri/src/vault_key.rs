//! Native OS Keychain + macOS Touch ID vault key storage (AB#1209 / Milestone 6).
//!
//! Packaged `wpp-desktop` runs on `tauri://localhost` (macOS/Linux) or
//! `http://tauri.localhost` (Windows), where WebAuthn PRF for `app.wordpuppi.com`
//! cannot execute. Instead, the desktop app stores a random 32-byte device secret
//! in the OS Keychain and returns it to the webview on demand (never persisted in
//! localStorage) so the client can derive a KEK via HKDF-SHA256 and wrap/unwrap
//! the Account Root Key (ARK).
//!
//! On signed macOS builds, items are stored in the Data Protection Keychain with
//! a `SecAccessControl` biometric policy (`SecAccessControlCreateWithFlags`).
//! Unsigned `tauri dev` binaries lack Keychain Sharing entitlements and receive
//! `errSecMissingEntitlement (-34018)`, so macOS seamlessly falls back to the
//! standard `keyring` login Keychain entry on `-34018`.
//!
//! The `login_desktop_key_*` commands store the Touch ID sign-in secret with the
//! same code but a stricter policy: a separate service, fingerprints only, and no
//! fallback, because a plain keychain item would be a password-less auto-login.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use zeroize::Zeroizing;

pub const SERVICE_NAME: &str = "com.wordpuppi.vault";
/// Never the vault's service: a login item must not read, replace or delete a vault item.
const LOGIN_SERVICE_NAME: &str = "com.wordpuppi.login";
const DEFAULT_LOGIN_PROMPT: &str = "sign in to WordPuppi";
const LOGIN_UNAVAILABLE: &str = "Touch ID sign-in is not available on this device";
const SECRET_LEN: usize = 32;
const MAX_KEY_PART_LEN: usize = 128;
#[cfg(target_os = "macos")]
const DEFAULT_BIOMETRIC_PROMPT: &str = "Unlock your WordPuppi vault";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopKeyBackend {
    BiometricDpKeychain,
    OsKeychain,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DesktopKeyCreateResult {
    pub secret_b64: String,
    pub backend: DesktopKeyBackend,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DesktopKeyAvailability {
    pub available: bool,
    pub biometry_supported: bool,
    pub platform: String,
}

fn validate_key_part(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("Invalid vault key {label}: must not be empty"));
    }
    if value.len() > MAX_KEY_PART_LEN {
        return Err(format!(
            "Invalid vault key {label}: exceeds {MAX_KEY_PART_LEN} characters"
        ));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "Invalid vault key {label}: only ASCII alphanumeric, '-', '_', and '.' are allowed"
        ));
    }
    Ok(())
}

/// Build and validate the OS Keychain account key (`"{env}:{user_pid}"`).
pub fn build_account_key(env: &str, user_pid: &str) -> Result<String, String> {
    validate_key_part("env", env)?;
    validate_key_part("user_pid", user_pid)?;
    Ok(format!("{env}:{user_pid}"))
}

/// Generate 32 CSPRNG bytes and encode them as standard base64.
fn generate_secret_b64() -> Zeroizing<String> {
    let mut raw = Zeroizing::new([0u8; SECRET_LEN]);
    OsRng.fill_bytes(&mut *raw);
    Zeroizing::new(STANDARD.encode(&*raw))
}

/// Decode and validate that a stored secret is valid base64 representing 32 non-zero bytes.
fn validate_secret_b64(encoded: &str) -> Result<Zeroizing<String>, String> {
    let trimmed = encoded.trim();
    let decoded = Zeroizing::new(
        STANDARD
            .decode(trimmed)
            .map_err(|_| "Stored desktop vault key is not valid base64".to_string())?,
    );
    if decoded.len() != SECRET_LEN {
        return Err(format!(
            "Stored desktop vault key has invalid length: expected {SECRET_LEN} bytes, got {}",
            decoded.len()
        ));
    }
    if decoded.iter().all(|&b| b == 0) {
        return Err("Stored desktop vault key is invalid (all-zero bytes)".to_string());
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

trait VaultKeyStore {
    fn store(
        &self,
        service: &str,
        account: &str,
        secret_b64: &str,
    ) -> Result<DesktopKeyBackend, String>;
    fn load(&self, service: &str, account: &str, prompt: Option<&str>) -> Result<String, String>;
    fn delete(&self, service: &str, account: &str) -> Result<bool, String>;
}

fn keyring_store(service: &str, account: &str, secret_b64: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(service, account)
        .map_err(|e| format!("Failed to initialize OS keychain entry: {e}"))?;
    entry
        .set_password(secret_b64)
        .map_err(|e| format!("Failed to store desktop vault key in OS keychain: {e}"))
}

fn keyring_load(service: &str, account: &str) -> Result<String, String> {
    let entry = keyring::Entry::new(service, account)
        .map_err(|e| format!("Failed to initialize OS keychain entry: {e}"))?;
    match entry.get_password() {
        Ok(secret) => Ok(secret),
        Err(keyring::Error::NoEntry) => Err("Desktop vault key not found".to_string()),
        Err(e) => Err(format!(
            "Failed to read desktop vault key from OS keychain: {e}"
        )),
    }
}

fn keyring_delete(service: &str, account: &str) -> Result<bool, String> {
    let entry = keyring::Entry::new(service, account)
        .map_err(|e| format!("Failed to initialize OS keychain entry: {e}"))?;
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(e) => Err(format!(
            "Failed to delete desktop vault key from OS keychain: {e}"
        )),
    }
}

#[cfg(target_os = "macos")]
mod macos_keychain {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use zeroize::Zeroizing;

    use super::{DEFAULT_BIOMETRIC_PROMPT, LOGIN_UNAVAILABLE, SERVICE_NAME};

    type CFAllocatorRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFIndex = isize;
    type CFOptionFlags = usize;
    type OSStatus = i32;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    // SecAccessControlCreateFlags (from Security/SecAccessControl.h)
    const K_SEC_ACCESS_CONTROL_USER_PRESENCE: CFOptionFlags = 1 << 0;
    const K_SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET: CFOptionFlags = 1 << 3;
    const K_SEC_ACCESS_CONTROL_DEVICE_PASSCODE: CFOptionFlags = 1 << 4;
    const K_SEC_ACCESS_CONTROL_OR: CFOptionFlags = 1 << 14;

    // OSStatus codes (from Security/SecBase.h)
    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_USER_CANCELED: OSStatus = -128;
    const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_MISSING_ENTITLEMENT: OSStatus = -34018;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;

        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrAccessControl: CFStringRef;
        static kSecAttrAccessibleWhenUnlockedThisDeviceOnly: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitOne: CFStringRef;
        static kSecUseOperationPrompt: CFStringRef;
        static kSecUseDataProtectionKeychain: CFStringRef;

        fn SecAccessControlCreateWithFlags(
            allocator: CFAllocatorRef,
            protection: CFTypeRef,
            flags: CFOptionFlags,
            error: *mut CFTypeRef,
        ) -> CFTypeRef;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
    }

    #[link(name = "LocalAuthentication", kind = "framework")]
    extern "C" {
        static LAErrorDomain: *const c_void;
    }

    /// RAII guard for owned CoreFoundation objects (`CFRelease` on drop).
    pub(super) struct CfRef(CFTypeRef);

    impl CfRef {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self(ptr))
            }
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfRef {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_string(s: &str) -> Option<CfRef> {
        let ptr = unsafe {
            CFStringCreateWithBytes(
                null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        CfRef::new(ptr)
    }

    fn cf_data(bytes: &[u8]) -> Option<CfRef> {
        let ptr = unsafe { CFDataCreate(null(), bytes.as_ptr(), bytes.len() as CFIndex) };
        CfRef::new(ptr)
    }

    fn cf_dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> Option<CfRef> {
        let keys: Vec<CFTypeRef> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<CFTypeRef> = pairs.iter().map(|(_, v)| *v).collect();
        let ptr = unsafe {
            CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                vals.as_ptr(),
                pairs.len() as CFIndex,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            )
        };
        CfRef::new(ptr)
    }

    /// Access-control flags to try in order; the first set macOS accepts is used.
    pub(super) type AccessPolicy = &'static [CFOptionFlags];

    /// Touch ID, or the Mac password as a fallback.
    pub(super) const VAULT_POLICY: AccessPolicy = &[
        K_SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET | K_SEC_ACCESS_CONTROL_USER_PRESENCE,
        K_SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET
            | K_SEC_ACCESS_CONTROL_OR
            | K_SEC_ACCESS_CONTROL_DEVICE_PASSCODE,
        K_SEC_ACCESS_CONTROL_USER_PRESENCE,
    ];

    /// Only the fingerprints enrolled now; the Mac password is not accepted.
    pub(super) const LOGIN_POLICY: AccessPolicy = &[K_SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET];

    /// Create a biometric-gated `SecAccessControlRef` (in-memory only; does not touch Keychain).
    pub(super) fn create_access_control(policy: AccessPolicy) -> Option<CfRef> {
        for &flags in policy {
            let mut err: CFTypeRef = null();
            let acl = unsafe {
                SecAccessControlCreateWithFlags(
                    null(),
                    kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                    flags,
                    &mut err,
                )
            };
            // Always release any returned CFErrorRef.
            let _err_guard = CfRef::new(err);
            if let Some(guard) = CfRef::new(acl) {
                return Some(guard);
            }
        }
        None
    }

    /// Check whether this Mac currently has biometric hardware available and enrolled.
    pub(super) fn biometry_supported() -> bool {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};

        // Keep LocalAuthentication.framework linked so LAContext is always loaded.
        if unsafe { LAErrorDomain }.is_null() {
            return false;
        }
        let Some(cls) = AnyClass::get(c"LAContext") else {
            return false;
        };
        unsafe {
            let ctx: *mut AnyObject = msg_send![cls, new];
            if ctx.is_null() {
                return false;
            }
            // LAPolicyDeviceOwnerAuthenticationWithBiometrics = 1
            let policy: isize = 1;
            let mut err: *mut AnyObject = null_mut();
            let can_eval: bool = msg_send![ctx, canEvaluatePolicy: policy, error: &mut err];
            let _: () = msg_send![ctx, release];
            can_eval
        }
    }

    /// Non-prompting, read-only probe for whether this process has the macOS Data
    /// Protection Keychain entitlements required for biometric-gated items.
    pub(super) fn dp_keychain_available() -> bool {
        let Some(cf_service) = cf_string(SERVICE_NAME) else {
            return false;
        };
        let Some(cf_account) = cf_string("__wpp_dp_probe__") else {
            return false;
        };
        let Some(query) = (unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, cf_service.as_ptr()),
                (kSecAttrAccount, cf_account.as_ptr()),
                (kSecUseDataProtectionKeychain, kCFBooleanTrue),
            ])
        }) else {
            return false;
        };

        let mut result: CFTypeRef = null();
        let status = unsafe { SecItemCopyMatching(query.as_ptr(), &mut result) };
        let _result_guard = CfRef::new(result);
        status == ERR_SEC_ITEM_NOT_FOUND || status == ERR_SEC_SUCCESS
    }

    pub(super) enum BiometricResult<T> {
        Ok(T),
        MissingEntitlement,
        NotFound,
        UserCanceled,
        AuthFailed,
        Error(OSStatus),
    }

    impl<T> BiometricResult<T> {
        /// Every outcome except success is an error; login has no fallback.
        pub(super) fn into_login_result(self) -> Result<T, String> {
            match self {
                Self::Ok(value) => Ok(value),
                Self::MissingEntitlement => Err(LOGIN_UNAVAILABLE.to_string()),
                // macOS also reports the item as missing once the enrolled fingerprints change.
                Self::NotFound => Err("Touch ID sign-in is not set up on this Mac, or its \
                     fingerprints have changed. Sign in another way and set it up again."
                    .to_string()),
                Self::UserCanceled => Err("Biometric authentication was cancelled".to_string()),
                Self::AuthFailed => Err("Biometric authentication failed. If the fingerprints on \
                     this Mac have changed, sign in another way and set up Touch ID again."
                    .to_string()),
                Self::Error(code) => Err(format!("Touch ID sign-in failed (status {code})")),
            }
        }
    }

    pub(super) fn delete_biometric(service: &str, account: &str) -> BiometricResult<bool> {
        let Some(cf_service) = cf_string(service) else {
            return BiometricResult::Error(-50);
        };
        let Some(cf_account) = cf_string(account) else {
            return BiometricResult::Error(-50);
        };
        let Some(query) = (unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, cf_service.as_ptr()),
                (kSecAttrAccount, cf_account.as_ptr()),
                (kSecUseDataProtectionKeychain, kCFBooleanTrue),
            ])
        }) else {
            return BiometricResult::Error(-50);
        };
        let status = unsafe { SecItemDelete(query.as_ptr()) };
        match status {
            ERR_SEC_SUCCESS => BiometricResult::Ok(true),
            ERR_SEC_ITEM_NOT_FOUND => BiometricResult::NotFound,
            ERR_SEC_MISSING_ENTITLEMENT => BiometricResult::MissingEntitlement,
            other => BiometricResult::Error(other),
        }
    }

    pub(super) fn store_biometric(
        service: &str,
        account: &str,
        secret_b64: &str,
        policy: AccessPolicy,
    ) -> BiometricResult<()> {
        let Some(acl) = create_access_control(policy) else {
            return BiometricResult::Error(-50);
        };
        let Some(cf_service) = cf_string(service) else {
            return BiometricResult::Error(-50);
        };
        let Some(cf_account) = cf_string(account) else {
            return BiometricResult::Error(-50);
        };
        let Some(cf_value) = cf_data(secret_b64.as_bytes()) else {
            return BiometricResult::Error(-50);
        };

        // Remove any prior item so replacement does not fail with errSecDuplicateItem.
        match delete_biometric(service, account) {
            BiometricResult::MissingEntitlement => return BiometricResult::MissingEntitlement,
            BiometricResult::Ok(_) | BiometricResult::NotFound => {}
            BiometricResult::Error(code) => return BiometricResult::Error(code),
            BiometricResult::UserCanceled => return BiometricResult::UserCanceled,
            BiometricResult::AuthFailed => return BiometricResult::AuthFailed,
        }

        let Some(attrs) = (unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, cf_service.as_ptr()),
                (kSecAttrAccount, cf_account.as_ptr()),
                (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                (kSecAttrAccessControl, acl.as_ptr()),
                (kSecValueData, cf_value.as_ptr()),
            ])
        }) else {
            return BiometricResult::Error(-50);
        };

        let status = unsafe { SecItemAdd(attrs.as_ptr(), null_mut()) };
        match status {
            ERR_SEC_SUCCESS => BiometricResult::Ok(()),
            ERR_SEC_MISSING_ENTITLEMENT => BiometricResult::MissingEntitlement,
            ERR_SEC_DUPLICATE_ITEM => BiometricResult::Error(ERR_SEC_DUPLICATE_ITEM),
            ERR_SEC_USER_CANCELED => BiometricResult::UserCanceled,
            ERR_SEC_AUTH_FAILED => BiometricResult::AuthFailed,
            other => BiometricResult::Error(other),
        }
    }

    pub(super) fn load_biometric(
        service: &str,
        account: &str,
        prompt: Option<&str>,
    ) -> BiometricResult<Zeroizing<String>> {
        let Some(cf_service) = cf_string(service) else {
            return BiometricResult::Error(-50);
        };
        let Some(cf_account) = cf_string(account) else {
            return BiometricResult::Error(-50);
        };
        let prompt_str = prompt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_BIOMETRIC_PROMPT);
        let Some(cf_prompt) = cf_string(prompt_str) else {
            return BiometricResult::Error(-50);
        };

        let Some(query) = (unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, cf_service.as_ptr()),
                (kSecAttrAccount, cf_account.as_ptr()),
                (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                (kSecReturnData, kCFBooleanTrue),
                (kSecMatchLimit, kSecMatchLimitOne),
                (kSecUseOperationPrompt, cf_prompt.as_ptr()),
            ])
        }) else {
            return BiometricResult::Error(-50);
        };

        let mut result: CFTypeRef = null();
        let status = unsafe { SecItemCopyMatching(query.as_ptr(), &mut result) };
        let result_guard = CfRef::new(result);

        match status {
            ERR_SEC_SUCCESS => {
                let Some(data_ref) = result_guard else {
                    return BiometricResult::NotFound;
                };
                let len = unsafe { CFDataGetLength(data_ref.as_ptr()) };
                if len <= 0 {
                    return BiometricResult::Error(-50);
                }
                let ptr = unsafe { CFDataGetBytePtr(data_ref.as_ptr()) };
                if ptr.is_null() {
                    return BiometricResult::Error(-50);
                }
                let bytes = Zeroizing::new(unsafe {
                    std::slice::from_raw_parts(ptr, len as usize).to_vec()
                });
                match String::from_utf8(bytes.to_vec()) {
                    Ok(s) => BiometricResult::Ok(Zeroizing::new(s)),
                    Err(_) => BiometricResult::Error(-50),
                }
            }
            ERR_SEC_ITEM_NOT_FOUND => BiometricResult::NotFound,
            ERR_SEC_MISSING_ENTITLEMENT => BiometricResult::MissingEntitlement,
            ERR_SEC_USER_CANCELED => BiometricResult::UserCanceled,
            ERR_SEC_AUTH_FAILED => BiometricResult::AuthFailed,
            other => BiometricResult::Error(other),
        }
    }
}

struct OsKeyStore;

impl VaultKeyStore for OsKeyStore {
    fn store(
        &self,
        service: &str,
        account: &str,
        secret_b64: &str,
    ) -> Result<DesktopKeyBackend, String> {
        #[cfg(target_os = "macos")]
        {
            // Unsigned debug builds (`tauri dev`) lack Data Protection Keychain
            // entitlements and return errSecMissingEntitlement (-34018); fall back
            // cleanly to standard keyring::Entry in that case (or on debug builds).
            if !cfg!(debug_assertions) {
                match macos_keychain::store_biometric(
                    service,
                    account,
                    secret_b64,
                    macos_keychain::VAULT_POLICY,
                ) {
                    macos_keychain::BiometricResult::Ok(()) => {
                        // Best-effort removal of any stale legacy keyring item.
                        let _ = keyring_delete(service, account);
                        return Ok(DesktopKeyBackend::BiometricDpKeychain);
                    }
                    macos_keychain::BiometricResult::MissingEntitlement => {
                        keyring_store(service, account, secret_b64)?;
                        return Ok(DesktopKeyBackend::OsKeychain);
                    }
                    macos_keychain::BiometricResult::UserCanceled => {
                        return Err("Biometric authentication was cancelled".to_string());
                    }
                    macos_keychain::BiometricResult::AuthFailed => {
                        return Err("Biometric authentication failed".to_string());
                    }
                    macos_keychain::BiometricResult::NotFound
                    | macos_keychain::BiometricResult::Error(_) => {
                        // If a Mac has no biometry or rejects DP keychain, fall back
                        // to standard OS Keychain so enrollment still works.
                        keyring_store(service, account, secret_b64)?;
                        return Ok(DesktopKeyBackend::OsKeychain);
                    }
                }
            }
            keyring_store(service, account, secret_b64)?;
            return Ok(DesktopKeyBackend::OsKeychain);
        }

        #[cfg(not(target_os = "macos"))]
        {
            keyring_store(service, account, secret_b64)?;
            Ok(DesktopKeyBackend::OsKeychain)
        }
    }

    fn load(&self, service: &str, account: &str, prompt: Option<&str>) -> Result<String, String> {
        #[cfg(target_os = "macos")]
        {
            if !cfg!(debug_assertions) {
                match macos_keychain::load_biometric(service, account, prompt) {
                    macos_keychain::BiometricResult::Ok(secret) => return Ok(secret.to_string()),
                    macos_keychain::BiometricResult::UserCanceled => {
                        return Err("Biometric authentication was cancelled".to_string());
                    }
                    macos_keychain::BiometricResult::AuthFailed => {
                        return Err("Biometric authentication failed".to_string());
                    }
                    macos_keychain::BiometricResult::NotFound
                    | macos_keychain::BiometricResult::MissingEntitlement => {
                        // Fall back to standard keyring::Entry (unsigned dev or
                        // non-biometric fallback item).
                        return keyring_load(service, account);
                    }
                    macos_keychain::BiometricResult::Error(code) => {
                        return Err(format!("Failed to read macOS Keychain item (status {code})"));
                    }
                }
            }
            let _ = prompt;
            return keyring_load(service, account);
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = prompt;
            keyring_load(service, account)
        }
    }

    fn delete(&self, service: &str, account: &str) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            let mut deleted = false;
            if !cfg!(debug_assertions) {
                match macos_keychain::delete_biometric(service, account) {
                    macos_keychain::BiometricResult::Ok(d) => deleted |= d,
                    macos_keychain::BiometricResult::NotFound
                    | macos_keychain::BiometricResult::MissingEntitlement => {}
                    macos_keychain::BiometricResult::Error(code) => {
                        return Err(format!(
                            "Failed to delete macOS Keychain item (status {code})"
                        ));
                    }
                    macos_keychain::BiometricResult::UserCanceled => {
                        return Err("Biometric authentication was cancelled".to_string());
                    }
                    macos_keychain::BiometricResult::AuthFailed => {
                        return Err("Biometric authentication failed".to_string());
                    }
                }
            }
            deleted |= keyring_delete(service, account)?;
            return Ok(deleted);
        }

        #[cfg(not(target_os = "macos"))]
        {
            keyring_delete(service, account)
        }
    }
}

/// Biometric Data Protection Keychain only. Unlike `OsKeyStore` it never touches
/// the plain login keychain, on store, load or delete.
struct BiometricKeyStore;

impl VaultKeyStore for BiometricKeyStore {
    fn store(
        &self,
        service: &str,
        account: &str,
        secret_b64: &str,
    ) -> Result<DesktopKeyBackend, String> {
        #[cfg(target_os = "macos")]
        if biometry_supported() {
            return macos_keychain::store_biometric(
                service,
                account,
                secret_b64,
                macos_keychain::LOGIN_POLICY,
            )
            .into_login_result()
            .map(|()| DesktopKeyBackend::BiometricDpKeychain);
        }
        let _ = (service, account, secret_b64);
        Err(LOGIN_UNAVAILABLE.to_string())
    }

    fn load(&self, service: &str, account: &str, prompt: Option<&str>) -> Result<String, String> {
        #[cfg(target_os = "macos")]
        if biometry_supported() {
            return macos_keychain::load_biometric(service, account, prompt)
                .into_login_result()
                .map(|secret| secret.to_string());
        }
        let _ = (service, account, prompt);
        Err(LOGIN_UNAVAILABLE.to_string())
    }

    fn delete(&self, service: &str, account: &str) -> Result<bool, String> {
        // Not gated on biometry_supported(): removal must work with the lid closed.
        #[cfg(target_os = "macos")]
        if !cfg!(debug_assertions) {
            return match macos_keychain::delete_biometric(service, account) {
                macos_keychain::BiometricResult::NotFound
                | macos_keychain::BiometricResult::MissingEntitlement => Ok(false),
                other => other.into_login_result(),
            };
        }
        let _ = (service, account);
        Ok(false)
    }
}

fn create_key_with_store(
    store: &dyn VaultKeyStore,
    service: &str,
    env: &str,
    user_pid: &str,
) -> Result<DesktopKeyCreateResult, String> {
    let account = build_account_key(env, user_pid)?;
    let secret = generate_secret_b64();
    let backend = store.store(service, &account, &secret)?;
    Ok(DesktopKeyCreateResult {
        secret_b64: secret.to_string(),
        backend,
    })
}

fn get_key_with_store(
    store: &dyn VaultKeyStore,
    service: &str,
    env: &str,
    user_pid: &str,
    prompt: Option<&str>,
) -> Result<String, String> {
    let account = build_account_key(env, user_pid)?;
    let raw = Zeroizing::new(store.load(service, &account, prompt)?);
    let validated = validate_secret_b64(&raw)?;
    Ok(validated.to_string())
}

fn delete_key_with_store(
    store: &dyn VaultKeyStore,
    service: &str,
    env: &str,
    user_pid: &str,
) -> Result<bool, String> {
    let account = build_account_key(env, user_pid)?;
    store.delete(service, &account)
}

fn create_login_secret_with_store(
    store: &dyn VaultKeyStore,
    env: &str,
    user_pid: &str,
) -> Result<String, String> {
    let error = match create_key_with_store(store, LOGIN_SERVICE_NAME, env, user_pid) {
        Ok(created) if created.backend == DesktopKeyBackend::BiometricDpKeychain => {
            return Ok(created.secret_b64);
        }
        Ok(created) => {
            drop(Zeroizing::new(created.secret_b64));
            LOGIN_UNAVAILABLE.to_string()
        }
        Err(error) => error,
    };
    let _ = delete_key_with_store(store, LOGIN_SERVICE_NAME, env, user_pid);
    Err(error)
}

fn get_login_secret_with_store(
    store: &dyn VaultKeyStore,
    env: &str,
    user_pid: &str,
    prompt: Option<&str>,
) -> Result<String, String> {
    let prompt = prompt
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(DEFAULT_LOGIN_PROMPT);
    get_key_with_store(store, LOGIN_SERVICE_NAME, env, user_pid, Some(prompt))
}

/// True only for a release build with enrolled Touch ID and the keychain entitlement.
fn biometry_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        !cfg!(debug_assertions)
            && macos_keychain::biometry_supported()
            && macos_keychain::dp_keychain_available()
    }
    #[cfg(not(target_os = "macos"))]
    false
}

#[tauri::command]
pub fn login_desktop_key_available() -> bool {
    biometry_supported()
}

#[tauri::command]
pub fn login_desktop_key_create(env: String, user_pid: String) -> Result<String, String> {
    create_login_secret_with_store(&BiometricKeyStore, &env, &user_pid)
}

// async: the keychain read blocks its thread until the Touch ID prompt closes.
#[tauri::command(async)]
pub fn login_desktop_key_get(
    env: String,
    user_pid: String,
    prompt: Option<String>,
) -> Result<String, String> {
    get_login_secret_with_store(&BiometricKeyStore, &env, &user_pid, prompt.as_deref())
}

#[tauri::command]
pub fn login_desktop_key_delete(env: String, user_pid: String) -> Result<bool, String> {
    delete_key_with_store(&BiometricKeyStore, LOGIN_SERVICE_NAME, &env, &user_pid)
}

#[tauri::command]
pub fn vault_desktop_key_available() -> DesktopKeyAvailability {
    let available = cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    ));

    DesktopKeyAvailability {
        available,
        biometry_supported: biometry_supported(),
        platform: std::env::consts::OS.to_string(),
    }
}

#[tauri::command]
pub fn vault_desktop_key_create(
    env: String,
    user_pid: String,
) -> Result<DesktopKeyCreateResult, String> {
    create_key_with_store(&OsKeyStore, SERVICE_NAME, &env, &user_pid)
}

// async: the keychain read blocks its thread until the Touch ID prompt closes.
#[tauri::command(async)]
pub fn vault_desktop_key_get(
    env: String,
    user_pid: String,
    prompt: Option<String>,
) -> Result<String, String> {
    get_key_with_store(&OsKeyStore, SERVICE_NAME, &env, &user_pid, prompt.as_deref())
}

#[tauri::command]
pub fn vault_desktop_key_delete(env: String, user_pid: String) -> Result<bool, String> {
    delete_key_with_store(&OsKeyStore, SERVICE_NAME, &env, &user_pid)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use base64::{engine::general_purpose::STANDARD, Engine as _};

    use super::{
        build_account_key, create_key_with_store, create_login_secret_with_store,
        delete_key_with_store, generate_secret_b64, get_key_with_store,
        get_login_secret_with_store, validate_secret_b64, vault_desktop_key_available,
        DesktopKeyAvailability, DesktopKeyBackend, DesktopKeyCreateResult, VaultKeyStore,
        DEFAULT_LOGIN_PROMPT, LOGIN_SERVICE_NAME, SECRET_LEN, SERVICE_NAME,
    };

    struct MemoryKeyStore {
        entries: Mutex<HashMap<(String, String), String>>,
        last_prompt: Mutex<Option<String>>,
        backend: DesktopKeyBackend,
    }

    impl Default for MemoryKeyStore {
        fn default() -> Self {
            Self::with_backend(DesktopKeyBackend::OsKeychain)
        }
    }

    impl MemoryKeyStore {
        fn with_backend(backend: DesktopKeyBackend) -> Self {
            Self {
                entries: Mutex::new(HashMap::new()),
                last_prompt: Mutex::new(None),
                backend,
            }
        }
    }

    impl VaultKeyStore for MemoryKeyStore {
        fn store(
            &self,
            service: &str,
            account: &str,
            secret_b64: &str,
        ) -> Result<DesktopKeyBackend, String> {
            self.entries
                .lock()
                .unwrap()
                .insert((service.to_string(), account.to_string()), secret_b64.to_string());
            Ok(self.backend)
        }

        fn load(
            &self,
            service: &str,
            account: &str,
            prompt: Option<&str>,
        ) -> Result<String, String> {
            *self.last_prompt.lock().unwrap() = prompt.map(str::to_string);
            self.entries
                .lock()
                .unwrap()
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .ok_or_else(|| "Desktop vault key not found".to_string())
        }

        fn delete(&self, service: &str, account: &str) -> Result<bool, String> {
            Ok(self
                .entries
                .lock()
                .unwrap()
                .remove(&(service.to_string(), account.to_string()))
                .is_some())
        }
    }

    #[test]
    fn account_key_accepts_valid_env_and_user_pid() {
        assert_eq!(
            build_account_key("prod", "usr_1234-abcd.01").unwrap(),
            "prod:usr_1234-abcd.01"
        );
        assert_eq!(
            build_account_key("qa", "550e8400-e29b-41d4-a716-446655440000").unwrap(),
            "qa:550e8400-e29b-41d4-a716-446655440000"
        );
    }

    #[test]
    fn account_key_rejects_empty_and_unsafe_characters() {
        for (env, pid) in [
            ("", "usr_1"),
            ("prod", ""),
            ("prod:extra", "usr_1"),
            ("prod", "usr:1"),
            ("prod/dev", "usr_1"),
            ("prod", "../etc/passwd"),
            ("prod ", "usr_1"),
            ("prod", "usr\n1"),
            ("prod", "usr\01"),
            ("pröd", "usr_1"),
            ("prod", "usr$1"),
        ] {
            assert!(
                build_account_key(env, pid).is_err(),
                "expected error for env={env:?}, pid={pid:?}"
            );
        }

        let too_long = "a".repeat(129);
        assert!(build_account_key(&too_long, "usr_1").is_err());
        assert!(build_account_key("prod", &too_long).is_err());
    }

    #[test]
    fn availability_serializes_expected_json_shape() {
        let info = DesktopKeyAvailability {
            available: true,
            biometry_supported: true,
            platform: "macos".to_string(),
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "available": true,
                "biometry_supported": true,
                "platform": "macos"
            })
        );

        let runtime = vault_desktop_key_available();
        assert!(runtime.available);
        assert_eq!(runtime.platform, std::env::consts::OS);
    }

    #[test]
    fn secret_generation_produces_32_byte_high_entropy_base64() {
        let a = generate_secret_b64();
        let b = generate_secret_b64();
        assert_ne!(&*a, &*b, "two CSPRNG keys must differ");

        let decoded_a = STANDARD.decode(&*a).unwrap();
        let decoded_b = STANDARD.decode(&*b).unwrap();
        assert_eq!(decoded_a.len(), SECRET_LEN);
        assert_eq!(decoded_b.len(), SECRET_LEN);
        assert!(decoded_a.iter().any(|&byte| byte != 0));
        assert!(decoded_b.iter().any(|&byte| byte != 0));
    }

    #[test]
    fn validate_secret_rejects_bad_base64_wrong_length_and_zeros() {
        assert!(validate_secret_b64("not-valid-base64!!!").is_err());
        assert!(validate_secret_b64(&STANDARD.encode([1u8; 16])).is_err());
        assert!(validate_secret_b64(&STANDARD.encode([1u8; 64])).is_err());
        assert!(validate_secret_b64(&STANDARD.encode([0u8; 32])).is_err());

        let valid = STANDARD.encode([0x5au8; 32]);
        assert_eq!(&*validate_secret_b64(&valid).unwrap(), &valid);
    }

    #[test]
    fn mock_store_create_get_delete_roundtrip() {
        let store = MemoryKeyStore::default();

        // Deleting a missing key is idempotent -> Ok(false).
        assert!(!delete_key_with_store(&store, SERVICE_NAME, "qa", "user_42").unwrap());
        assert!(get_key_with_store(&store, SERVICE_NAME, "qa", "user_42", None).is_err());

        // Create stores under com.wordpuppi.vault / qa:user_42 and returns valid 32B base64.
        let created = create_key_with_store(&store, SERVICE_NAME, "qa", "user_42").unwrap();
        assert_eq!(created.backend, DesktopKeyBackend::OsKeychain);
        assert_eq!(STANDARD.decode(&created.secret_b64).unwrap().len(), SECRET_LEN);
        assert!(store
            .entries
            .lock()
            .unwrap()
            .contains_key(&(SERVICE_NAME.to_string(), "qa:user_42".to_string())));

        // Get retrieves the exact secret and forwards prompt.
        let fetched =
            get_key_with_store(&store, SERVICE_NAME, "qa", "user_42", Some("Unlock QA vault")).unwrap();
        assert_eq!(fetched, created.secret_b64);
        assert_eq!(
            store.last_prompt.lock().unwrap().as_deref(),
            Some("Unlock QA vault")
        );

        // Delete removes it and is idempotent on second call.
        assert!(delete_key_with_store(&store, SERVICE_NAME, "qa", "user_42").unwrap());
        assert!(!delete_key_with_store(&store, SERVICE_NAME, "qa", "user_42").unwrap());
        assert!(get_key_with_store(&store, SERVICE_NAME, "qa", "user_42", None).is_err());
    }

    #[test]
    fn create_result_serializes_expected_json_shape() {
        let biometric = DesktopKeyCreateResult {
            secret_b64: "abc123==".to_string(),
            backend: DesktopKeyBackend::BiometricDpKeychain,
        };
        assert_eq!(
            serde_json::to_value(&biometric).unwrap(),
            serde_json::json!({
                "secret_b64": "abc123==",
                "backend": "biometric_dp_keychain"
            })
        );

        let fallback = DesktopKeyCreateResult {
            secret_b64: "xyz789==".to_string(),
            backend: DesktopKeyBackend::OsKeychain,
        };
        assert_eq!(
            serde_json::to_value(&fallback).unwrap(),
            serde_json::json!({
                "secret_b64": "xyz789==",
                "backend": "os_keychain"
            })
        );
    }

    #[test]
    fn create_key_with_store_reports_backend_returned_by_store() {
        let dp_store = MemoryKeyStore::with_backend(DesktopKeyBackend::BiometricDpKeychain);
        let dp_created = create_key_with_store(&dp_store, SERVICE_NAME, "prod", "user_dp").unwrap();
        assert_eq!(dp_created.backend, DesktopKeyBackend::BiometricDpKeychain);
        assert_eq!(STANDARD.decode(&dp_created.secret_b64).unwrap().len(), SECRET_LEN);

        let os_store = MemoryKeyStore::with_backend(DesktopKeyBackend::OsKeychain);
        let os_created = create_key_with_store(&os_store, SERVICE_NAME, "prod", "user_os").unwrap();
        assert_eq!(os_created.backend, DesktopKeyBackend::OsKeychain);
        assert_eq!(STANDARD.decode(&os_created.secret_b64).unwrap().len(), SECRET_LEN);
    }

    #[test]
    fn availability_disables_biometry_under_debug_assertions() {
        if cfg!(debug_assertions) {
            let runtime = vault_desktop_key_available();
            assert!(!runtime.biometry_supported);
        }
    }

    #[test]
    fn get_rejects_corrupted_store_value() {
        let store = MemoryKeyStore::default();
        store
            .store(SERVICE_NAME, "prod:user_9", &STANDARD.encode([7u8; 12]))
            .unwrap();
        let err = get_key_with_store(&store, SERVICE_NAME, "prod", "user_9", None).unwrap_err();
        assert!(err.contains("expected 32 bytes"), "unexpected error: {err}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_access_control_object_constructs_cleanly() {
        use super::macos_keychain::{create_access_control, LOGIN_POLICY, VAULT_POLICY};
        for policy in [VAULT_POLICY, LOGIN_POLICY] {
            assert!(
                create_access_control(policy).is_some(),
                "SecAccessControlCreateWithFlags should construct a valid access control handle"
            );
        }
    }

    #[test]
    fn login_create_refuses_a_plain_keychain_store_and_cleans_up() {
        let store = MemoryKeyStore::with_backend(DesktopKeyBackend::OsKeychain);
        let vault = create_key_with_store(&store, SERVICE_NAME, "prod", "user_1").unwrap();

        assert!(create_login_secret_with_store(&store, "prod", "user_1").is_err());

        assert_eq!(store.entries.lock().unwrap().len(), 1);
        assert_eq!(
            get_key_with_store(&store, SERVICE_NAME, "prod", "user_1", None).unwrap(),
            vault.secret_b64
        );
    }

    #[test]
    fn login_create_cleans_up_when_the_store_fails_midway() {
        struct FailsAfterWrite(MemoryKeyStore);
        impl VaultKeyStore for FailsAfterWrite {
            fn store(&self, s: &str, a: &str, secret: &str) -> Result<DesktopKeyBackend, String> {
                self.0.store(s, a, secret)?;
                Err("boom".to_string())
            }
            fn load(&self, s: &str, a: &str, p: Option<&str>) -> Result<String, String> {
                self.0.load(s, a, p)
            }
            fn delete(&self, s: &str, a: &str) -> Result<bool, String> {
                self.0.delete(s, a)
            }
        }
        let store = FailsAfterWrite(MemoryKeyStore::default());
        let err = create_login_secret_with_store(&store, "prod", "user_1").unwrap_err();
        assert_eq!(err, "boom");
        assert!(store.0.entries.lock().unwrap().is_empty());
    }

    #[test]
    fn login_and_vault_items_never_touch_each_other() {
        assert_ne!(LOGIN_SERVICE_NAME, SERVICE_NAME);
        let store = MemoryKeyStore::with_backend(DesktopKeyBackend::BiometricDpKeychain);
        let (env, pid) = ("prod", "user_1");

        let vault = create_key_with_store(&store, SERVICE_NAME, env, pid).unwrap().secret_b64;
        assert!(get_login_secret_with_store(&store, env, pid, None).is_err());
        assert!(!delete_key_with_store(&store, LOGIN_SERVICE_NAME, env, pid).unwrap());

        create_login_secret_with_store(&store, env, pid).unwrap();
        let login = create_login_secret_with_store(&store, env, pid).unwrap();
        assert_ne!(login, vault);
        assert_eq!(get_key_with_store(&store, SERVICE_NAME, env, pid, None).unwrap(), vault);

        assert!(delete_key_with_store(&store, SERVICE_NAME, env, pid).unwrap());
        assert_eq!(get_login_secret_with_store(&store, env, pid, None).unwrap(), login);
    }

    #[test]
    fn login_get_never_shows_the_vault_prompt() {
        let store = MemoryKeyStore::with_backend(DesktopKeyBackend::BiometricDpKeychain);
        create_login_secret_with_store(&store, "prod", "user_1").unwrap();
        for (prompt, shown) in [
            (None, DEFAULT_LOGIN_PROMPT),
            (Some("  "), DEFAULT_LOGIN_PROMPT),
            (Some("sign in as Ana"), "sign in as Ana"),
        ] {
            get_login_secret_with_store(&store, "prod", "user_1", prompt).unwrap();
            assert_eq!(store.last_prompt.lock().unwrap().as_deref(), Some(shown));
        }
    }

    // Debug builds return before any keychain call, so the real commands are safe to run here.
    #[cfg(debug_assertions)]
    #[test]
    fn login_commands_are_unavailable_in_debug_builds() {
        let (env, pid) = (|| "qa".to_string(), || "user_1".to_string());
        assert!(!super::login_desktop_key_available());
        assert_eq!(
            super::login_desktop_key_create(env(), pid()).unwrap_err(),
            super::LOGIN_UNAVAILABLE
        );
        assert_eq!(
            super::login_desktop_key_get(env(), pid(), None).unwrap_err(),
            super::LOGIN_UNAVAILABLE
        );
        assert!(!super::login_desktop_key_delete(env(), pid()).unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn login_treats_every_biometric_failure_as_an_error() {
        use super::macos_keychain::BiometricResult;
        for (result, expected) in [
            (BiometricResult::MissingEntitlement, "not available"),
            (BiometricResult::NotFound, "fingerprints have changed"),
            (BiometricResult::UserCanceled, "cancelled"),
            (BiometricResult::AuthFailed, "have changed"),
            (BiometricResult::Error(-25308), "-25308"),
        ] {
            let err = BiometricResult::<()>::into_login_result(result).unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
    }
}
