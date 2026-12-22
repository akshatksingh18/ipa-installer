use std::{fs, path::PathBuf};

use apple_codesign::{
    SigningSettings,
    cryptography::{InMemoryPrivateKey, PrivateKey},
};
use rcgen::{DnType, KeyPair, PKCS_RSA_SHA256};
use rsa::{
    PrivateKey as RsaPrivateKey,
    pkcs1::EncodeRsaPublicKey,
    pkcs8::{DecodePrivateKey, EncodePrivateKey},
};
use x509_certificate::{CapturedX509Certificate, X509Certificate};

use crate::{
    Error,
    developer::{DeveloperSession, qh::certs::Cert},
};

pub struct CertificateIdentity {
    pub cert: Option<CapturedX509Certificate>,
    pub key: Option<Box<dyn PrivateKey>>,
    pub machine_id: Option<String>,
    pub serial_number: Option<String>,
    pub p12_data: Option<Vec<u8>>,
    pub new: bool,
}

impl CertificateIdentity {
    // Use for cli context or if you actually store pems? why would you do that though
    pub async fn new_with_paths(paths: Option<Vec<PathBuf>>) -> Result<Self, Error> {
        let mut cert = Self {
            cert: None,
            key: None,
            machine_id: None,
            p12_data: None,
            serial_number: None,
            new: false,
        };

        if let Some(paths) = paths {
            for path in &paths {
                let pem_data = fs::read(path)?;
                cert.resolve_certificate_from_contents(pem_data)?;
            }
        }

        Ok(cert)
    }

    /// Finds the account's certificate that belongs to an existing private key (PKCS#8 PEM).
    pub async fn from_saved_key(
        session: &DeveloperSession,
        team_id: &String,
        key_pem: &str,
    ) -> Result<Option<Self>, Error> {
        let priv_key = RsaPrivateKey::from_pkcs8_pem(key_pem)?;
        let certs = session.qh_list_certs(team_id).await?.certificates;

        let mut identity = Self::empty();
        match identity.find_certificate(certs, &priv_key)? {
            Some(cert) => {
                identity.load_pair(&cert, key_pem)?;
                Ok(Some(identity))
            }
            None => Ok(None),
        }
    }

    /// Makes a private key (PKCS#8 PEM). Save it before `request_new`, so a failure after Apple
    /// issues the certificate cannot lose it.
    pub fn new_key() -> Result<String, Error> {
        let priv_key = RsaPrivateKey::new(&mut getrandom::SysRng, 2048)?;
        Ok(priv_key.to_pkcs8_pem(Default::default())?.to_string())
    }

    /// Requests a new certificate for an already saved private key (PKCS#8 PEM).
    /// Never revokes: at Apple's certificate limit this returns the API error (code 7460).
    pub async fn request_new(
        session: &DeveloperSession,
        team_id: &String,
        machine_name: &String,
        key_pem: &str,
    ) -> Result<Self, Error> {
        let priv_key = RsaPrivateKey::from_pkcs8_pem(key_pem)?;
        let mut identity = Self::empty();
        let cert = identity
            .request_new_certificate(session, team_id, machine_name, &priv_key)
            .await?;
        identity.load_pair(&cert, key_pem)?;
        identity.new = true;
        Ok(identity)
    }

    fn empty() -> Self {
        Self {
            cert: None,
            key: None,
            machine_id: None,
            p12_data: None,
            serial_number: None,
            new: false,
        }
    }

    fn load_pair(&mut self, cert: &Cert, key_pem: &str) -> Result<(), Error> {
        let content = cert
            .cert_content
            .as_ref()
            .ok_or(Error::CertificatePemMissing)?;
        self.cert = Some(CapturedX509Certificate::from_der(content.as_ref())?);
        self.resolve_certificate_from_contents(key_pem.as_bytes().to_vec())
    }

    fn set_machine_id(&mut self, machine_id: String) {
        self.machine_id = Some(machine_id);
    }

    fn set_serial_number(&mut self, serial_number: String) {
        self.serial_number = Some(serial_number);
    }

    // applecodesign-rs needs our contents as strings to sign
    fn resolve_certificate_from_contents(&mut self, contents: Vec<u8>) -> Result<(), Error> {
        for pem in pem::parse_many(contents).map_err(Error::Pem)? {
            match pem.tag() {
                "CERTIFICATE" => {
                    self.cert = Some(CapturedX509Certificate::from_der(pem.contents())?);
                }
                "PRIVATE KEY" => {
                    self.key = Some(Box::new(InMemoryPrivateKey::from_pkcs8_der(
                        pem.contents(),
                    )?));
                }
                "RSA PRIVATE KEY" => {
                    self.key = Some(Box::new(InMemoryPrivateKey::from_pkcs1_der(
                        pem.contents(),
                    )?));
                }
                tag => log::debug!("(unhandled PEM tag {}; ignoring)", tag),
            }
        }

        Ok(())
    }
}

impl CertificateIdentity {
    fn find_certificate(
        &mut self,
        certs: Vec<Cert>,
        priv_key: &RsaPrivateKey,
    ) -> Result<Option<Cert>, Error> {
        let pub_key_der_obj = priv_key.to_public_key().to_pkcs1_der()?.as_bytes().to_vec();

        for cert in certs {
            let Some(cert_content) = &cert.cert_content else {
                continue;
            };
            let parsed_cert = X509Certificate::from_der(cert_content)?;
            if pub_key_der_obj == parsed_cert.public_key_data().as_ref() {
                if let Some(ref machine_id) = cert.machine_id {
                    self.set_machine_id(machine_id.clone());
                }
                self.set_serial_number(cert.serial_number.clone());
                return Ok(Some(cert));
            }
        }

        Ok(None)
    }

    async fn request_new_certificate(
        &mut self,
        session: &DeveloperSession,
        team_id: &String,
        machine_name: &String,
        priv_key: &RsaPrivateKey,
    ) -> Result<Cert, Error> {
        let priv_key_der = priv_key.to_pkcs8_der()?;
        let priv_key_pair = KeyPair::from_der(priv_key_der.as_bytes())?;

        let mut params = rcgen::CertificateParams::new(vec![]);
        params.alg = &PKCS_RSA_SHA256;
        params.key_pair = Some(priv_key_pair);

        let dn = &mut params.distinguished_name;
        dn.push(DnType::CountryName, "US");
        dn.push(DnType::StateOrProvinceName, "STATE");
        dn.push(DnType::LocalityName, "LOCAL");
        dn.push(DnType::OrganizationName, "ORGNIZATION");
        dn.push(DnType::CommonName, "CN");

        let cert_csr = rcgen::Certificate::from_params(params)?.serialize_request_pem()?;

        let cert_id = session
            .qh_submit_cert_csr(team_id, cert_csr, machine_name)
            .await?
            .cert_request;

        // We need to save the machine_id for our P12
        if let Some(ref machine_id) = cert_id.machine_id {
            self.set_machine_id(machine_id.clone());
        }

        self.set_serial_number(cert_id.serial_num.clone());

        // We request again, and hope this has our new certificate
        // ready.... if not then woops... thats too bad isnt it
        let certs = session
            .qh_list_certs(&team_id)
            .await?
            .certificates
            .into_iter()
            .find(|c| c.certificate_id == cert_id.certificate_id);

        certs.ok_or(Error::CertificatePemMissing)
    }
}

impl CertificateIdentity {
    pub fn load_into_signing_settings<'settings, 'slf: 'settings>(
        &'slf self,
        settings: &'settings mut SigningSettings<'slf>,
    ) -> Result<(), Error> {
        let signing_cert = self.cert.clone().ok_or(Error::CertificatePemMissing)?;
        let signing_key = self.key.as_ref().ok_or(Error::CertificatePemMissing)?;

        settings.set_signing_key(signing_key.as_key_info_signer(), signing_cert);
        settings.chain_apple_certificates();
        settings.set_team_id_from_signing_certificate();

        Ok(())
    }
}
