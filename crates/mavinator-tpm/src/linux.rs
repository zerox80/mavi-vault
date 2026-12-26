use std::path::Path;
use std::str::FromStr;

use mavinator_core::{SealError, Sealer, crypto::Key};
use tss_esapi::{
    Context, TctiNameConf, WrapperErrorKind,
    attributes::{ObjectAttributesBuilder, SessionAttributesBuilder},
    constants::{PropertyTag, SessionType, response_code::Tss2ResponseCodeKind},
    handles::{KeyHandle, ObjectHandle, SessionHandle},
    interface_types::{
        algorithm::{HashingAlgorithm, PublicAlgorithm},
        ecc::EccCurve,
        resource_handles::Hierarchy,
        session_handles::AuthSession,
    },
    structures::{
        Auth, Digest, EccPoint, KeyedHashScheme, Private, Public, PublicBuilder, PublicEccParametersBuilder,
        PublicKeyedHashParameters, SensitiveData, SymmetricDefinition, SymmetricDefinitionObject,
    },
    tcti_ldr::DeviceConfig,
    traits::{Marshall, UnMarshall},
};
use zeroize::Zeroizing;

use crate::{BACKEND, Lockout, blob, pin_auth_value};

const DEVICE: &str = "/dev/tpmrm0";

pub struct Tpm2 {
    tcti: TctiNameConf,
}

fn other(e: impl std::fmt::Display) -> SealError {
    SealError::Other(e.to_string())
}

/// Maps TPM authorization failures to the errors the UI can explain.
fn map_auth(e: tss_esapi::Error) -> SealError {
    if let tss_esapi::Error::Tss2Error(rc) = e {
        match rc.kind() {
            Some(Tss2ResponseCodeKind::AuthFail | Tss2ResponseCodeKind::BadAuth) => return SealError::WrongPin,
            Some(Tss2ResponseCodeKind::Lockout) => return SealError::LockedOut,
            _ => {}
        }
    }
    other(e)
}

/// Template of the standard storage root key (TCG "SRK", ECC P-256).
fn srk_template() -> tss_esapi::Result<Public> {
    let attrs = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_sensitive_data_origin(true)
        .with_user_with_auth(true)
        .with_no_da(true)
        .with_restricted(true)
        .with_decrypt(true)
        .build()?;
    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::Ecc)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attrs)
        .with_ecc_parameters(
            PublicEccParametersBuilder::new_restricted_decryption_key(SymmetricDefinitionObject::AES_128_CFB, EccCurve::NistP256)
                .build()?,
        )
        .with_ecc_unique_identifier(EccPoint::default())
        .build()
}

/// Template of the sealed object holding the key-encryption key.
fn sealed_template() -> tss_esapi::Result<Public> {
    let attrs = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_user_with_auth(true)
        .build()?;
    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::KeyedHash)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attrs)
        .with_keyed_hash_parameters(PublicKeyedHashParameters::new(KeyedHashScheme::Null))
        .with_keyed_hash_unique_identifier(Digest::default())
        .build()
}

fn create_primary(ctx: &mut Context) -> tss_esapi::Result<KeyHandle> {
    ctx.execute_with_nullauth_session(|ctx| {
        ctx.create_primary(Hierarchy::Owner, srk_template()?, None, None, None, None)
    })
    .map(|r| r.key_handle)
}

/// Salted HMAC session (salt encrypted to the SRK) with command and response parameter encryption.
fn encrypted_session(ctx: &mut Context, salt_key: KeyHandle) -> tss_esapi::Result<AuthSession> {
    let session = ctx
        .start_auth_session(
            Some(salt_key),
            None,
            None,
            SessionType::Hmac,
            SymmetricDefinition::AES_128_CFB,
            HashingAlgorithm::Sha256,
        )?
        .ok_or(tss_esapi::Error::WrapperError(WrapperErrorKind::WrongValueFromTpm))?;
    let (attrs, mask) = SessionAttributesBuilder::new()
        .with_decrypt(true)
        .with_encrypt(true)
        .with_continue_session(true)
        .build();
    ctx.tr_sess_set_attributes(session, attrs, mask)?;
    Ok(session)
}

fn flush_session(ctx: &mut Context, s: AuthSession) {
    let _ = ctx.flush_context(ObjectHandle::from(SessionHandle::from(s)));
}

fn auth_from_pin(pin: &[u8]) -> tss_esapi::Result<Auth> {
    Auth::try_from(pin_auth_value(pin).as_slice())
}

impl Tpm2 {
    /// True if this machine exposes a TPM 2.0 resource manager device.
    pub fn is_present() -> bool {
        Path::new(DEVICE).exists()
    }

    /// Connects to the TPM (honours `TPM2TOOLS_TCTI`/`TCTI`, otherwise `/dev/tpmrm0`).
    pub fn open() -> Result<Self, SealError> {
        let tcti = match TctiNameConf::from_environment_variable() {
            Ok(t) => t,
            Err(_) => TctiNameConf::Device(DeviceConfig::from_str(DEVICE).map_err(other)?),
        };
        let tpm = Self { tcti };
        tpm.context()?;
        Ok(tpm)
    }

    fn context(&self) -> Result<Context, SealError> {
        Context::new(self.tcti.clone()).map_err(|e| {
            SealError::Unavailable(match std::fs::File::open(DEVICE) {
                Err(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
                    "no permission for /dev/tpmrm0 (user must be in the group 'tss')".into()
                }
                Err(io) if io.kind() == std::io::ErrorKind::NotFound => "no TPM 2.0 found".into(),
                _ => e.to_string(),
            })
        })
    }

    /// Reads the settings of the dictionary-attack protection. Needs no authorization.
    pub fn lockout(&self) -> Result<Lockout, SealError> {
        let mut ctx = self.context()?;
        let mut get = |tag| {
            ctx.get_tpm_property(tag).map_err(other)?.ok_or_else(|| other("the TPM does not report its lockout settings"))
        };
        Ok(Lockout::from_properties(
            get(PropertyTag::Permanent)?,
            get(PropertyTag::MaxAuthFail)?,
            get(PropertyTag::LockoutInterval)?,
        ))
    }

    fn seal_with(ctx: &mut Context, primary: KeyHandle, secret: &[u8; 32], pin: Option<&[u8]>) -> tss_esapi::Result<Vec<u8>> {
        let auth = pin.map(auth_from_pin).transpose()?;
        let data = SensitiveData::try_from(&secret[..])?;
        let public = sealed_template()?;
        let session = encrypted_session(ctx, primary)?;
        let res = ctx.execute_with_session(Some(session), |ctx| ctx.create(primary, public, auth, Some(data), None, None));
        flush_session(ctx, session);
        let res = res?;
        Ok(blob::encode(&res.out_public.marshall()?, res.out_private.value()))
    }

    fn unseal_with(ctx: &mut Context, primary: KeyHandle, public: Public, private: Private, pin: Option<&[u8]>) -> Result<Key, SealError> {
        // Loading fails if the object was created by a different TPM (or before a TPM clear).
        let object = ctx
            .execute_with_nullauth_session(|ctx| ctx.load(primary, private, public))
            .map_err(|_: tss_esapi::Error| SealError::WrongDevice)?;
        let res = (|| -> tss_esapi::Result<SensitiveData> {
            if let Some(pin) = pin {
                ctx.tr_set_auth(object.into(), auth_from_pin(pin)?)?;
            }
            let session = encrypted_session(ctx, primary)?;
            let r = ctx.execute_with_session(Some(session), |ctx| ctx.unseal(object.into()));
            flush_session(ctx, session);
            r
        })();
        let _ = ctx.flush_context(object.into());
        let data = res.map_err(map_auth)?;
        let bytes: &[u8] = data.value();
        if bytes.len() != 32 {
            return Err(other("unexpected length of the unsealed data"));
        }
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(bytes);
        Ok(key)
    }
}

impl Sealer for Tpm2 {
    fn backend(&self) -> &str {
        BACKEND
    }

    fn seal(&self, secret: &[u8; 32], pin: Option<&[u8]>) -> Result<Vec<u8>, SealError> {
        let mut ctx = self.context()?;
        let primary = create_primary(&mut ctx).map_err(other)?;
        let res = Self::seal_with(&mut ctx, primary, secret, pin);
        let _ = ctx.flush_context(primary.into());
        res.map_err(other)
    }

    fn unseal(&self, sealed: &[u8], pin: Option<&[u8]>) -> Result<Key, SealError> {
        let (public, private) = blob::decode(sealed)?;
        let public = Public::unmarshall(public).map_err(other)?;
        let private = Private::try_from(private).map_err(other)?;
        let mut ctx = self.context()?;
        let primary = create_primary(&mut ctx).map_err(other)?;
        let res = Self::unseal_with(&mut ctx, primary, public, private, pin);
        let _ = ctx.flush_context(primary.into());
        res
    }

    /// Loading needs no PIN, so it tells whether the object belongs to this TPM for free.
    fn is_own(&self, sealed: &[u8]) -> Option<bool> {
        let (public, private) = blob::decode(sealed).ok()?;
        let public = Public::unmarshall(public).ok()?;
        let private = Private::try_from(private).ok()?;
        let mut ctx = self.context().ok()?;
        let primary = create_primary(&mut ctx).ok()?;
        let loaded = ctx.execute_with_nullauth_session(|ctx| ctx.load(primary, private, public));
        if let Ok(obj) = loaded {
            let _ = ctx.flush_context(obj.into());
        }
        let _ = ctx.flush_context(primary.into());
        Some(loaded.is_ok())
    }
}

#[cfg(test)]
mod tests {
    //! Need a real TPM and membership in group `tss`:
    //! `sg tss -c "cargo test -p mavinator-tpm -- --ignored"`

    use super::*;

    #[test]
    #[ignore = "needs a real TPM"]
    fn seal_unseal_roundtrip() {
        let tpm = Tpm2::open().unwrap();
        let secret = [42u8; 32];
        for pin in [Some(&b"246810"[..]), None] {
            let sealed = tpm.seal(&secret, pin).unwrap();
            assert_eq!(*tpm.unseal(&sealed, pin).unwrap(), secret);
        }
    }

    #[test]
    #[ignore = "needs a real TPM"]
    fn lockout_settings_are_readable() {
        let l = Tpm2::open().unwrap().lockout().unwrap();
        println!("{l:?}: {:?}", l.warning());
        assert!(l.max_tries > 0);
    }

    #[test]
    #[ignore = "uses up a failed attempt of the TPM dictionary-attack protection"]
    fn wrong_pin_is_reported() {
        let tpm = Tpm2::open().unwrap();
        let sealed = tpm.seal(&[1u8; 32], Some(b"246810")).unwrap();
        assert!(matches!(tpm.unseal(&sealed, Some(b"000000")), Err(SealError::WrongPin)));
    }

    #[test]
    #[ignore = "needs a real TPM"]
    fn foreign_blob_is_wrong_device() {
        let tpm = Tpm2::open().unwrap();
        let mut sealed = tpm.seal(&[1u8; 32], None).unwrap();
        // Corrupt the encrypted private part: the TPM's integrity check rejects it on load,
        // exactly like a blob from another TPM.
        let n = sealed.len();
        sealed[n - 5] ^= 0xff;
        assert!(matches!(tpm.unseal(&sealed, None), Err(SealError::WrongDevice)));
    }
}
