//! The server's side of the password proof (SRP), so that a wrong password
//! or wrong arithmetic fails as it would at Telegram.

use grammers_tl_types::types;
use hmac::Hmac;
use num_bigint::BigUint;
use sha2::{Digest, Sha256, Sha512};

/// The 2048-bit group of RFC 3526.
const PRIME: &str = "\
    FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA6\
    3B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245\
    E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F2411\
    7C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F\
    83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08\
    CA18217C32905E462E36CE3BE39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9\
    DE2BCBF6955817183995497CEA956AE515D2261898FA051015728E5A8AACAA68FFFFFFFF\
    FFFFFFFF";
const G: u32 = 2;
pub(super) const SRP_ID: i64 = 77;

fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    parts.iter().for_each(|part| hash.update(part));
    hash.finalize().into()
}

fn padded(number: &BigUint) -> Vec<u8> {
    let bytes = number.to_bytes_be();
    [vec![0; 256 - bytes.len()], bytes].concat()
}

pub(super) struct Lock {
    prime: BigUint,
    salt1: Vec<u8>,
    salt2: Vec<u8>,
    secret: BigUint,
    /// What the server keeps in place of the password.
    verifier: BigUint,
}

impl Lock {
    pub(super) fn new(password: &str) -> Self {
        let (salt1, salt2) = (b"salt-one".to_vec(), b"salt-two".to_vec());
        let prime = BigUint::parse_bytes(PRIME.as_bytes(), 16).expect("a number");
        let around = |salt: &[u8], data: &[u8]| sha(&[salt, data, salt]);
        let first = around(&salt2, &around(&salt1, password.as_bytes()));
        let mut long = [0; 64];
        pbkdf2::pbkdf2::<Hmac<Sha512>>(&first, &salt1, 100_000, &mut long).expect("a key");
        let x = BigUint::from_bytes_be(&around(&salt2, &long));
        let verifier = BigUint::from(G).modpow(&x, &prime);
        let secret = BigUint::from_bytes_be(&[0x5a; 256]);
        Self { prime, salt1, salt2, secret, verifier }
    }

    pub(super) fn algorithm(
        &self,
    ) -> types::PasswordKdfAlgoSha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow {
        types::PasswordKdfAlgoSha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow {
            salt1: self.salt1.clone(),
            salt2: self.salt2.clone(),
            g: G as i32,
            p: padded(&self.prime),
        }
    }

    pub(super) fn public(&self) -> Vec<u8> {
        let k = sha(&[&padded(&self.prime), &padded(&BigUint::from(G))]);
        let k = BigUint::from_bytes_be(&k);
        let power = BigUint::from(G).modpow(&self.secret, &self.prime);
        padded(&((k * &self.verifier + power) % &self.prime))
    }

    pub(super) fn opens(&self, a: &[u8], proof: &[u8]) -> bool {
        let (p, g, b) = (padded(&self.prime), padded(&BigUint::from(G)), self.public());
        let a = BigUint::from_bytes_be(a);
        let u = BigUint::from_bytes_be(&sha(&[&padded(&a), &b]));
        let shared = (&a * self.verifier.modpow(&u, &self.prime)) % &self.prime;
        let key = sha(&[&padded(&shared.modpow(&self.secret, &self.prime))]);
        let mixed: Vec<u8> = sha(&[&p]).iter().zip(sha(&[&g])).map(|(p, g)| p ^ g).collect();
        let salts = (sha(&[&self.salt1]), sha(&[&self.salt2]));
        sha(&[&mixed, &salts.0, &salts.1, &padded(&a), &b, &key]) == proof
    }
}
