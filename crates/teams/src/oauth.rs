//! Microsoft OAuth credentials for Teams with a Microsoft first-party public
//! client, without the Azure CLI installed.
//!
//! The default client is the Azure CLI's public client ID, which Microsoft
//! already lets request IC3 and Graph tokens (the [`azure_cli`](crate::azure_cli)
//! path depends on the same app). Sign in once with [`OAuthConfig::sign_in`];
//! the refresh token is stored by auth-sdk in the OS credential store, keyed by
//! namespace, client, account and coordination directory, not by resource, so
//! one sign-in serves every audience in [`OAuthConfig::options`]. Access is a
//! Microsoft policy, not a contract: a tenant can block the client.
use crate::{
    auth::{AccessToken, Audience, TokenProvider},
    Account, Error, ErrorCode, OperationContext, Result, TenantId, UserId,
};
use async_trait::async_trait;
use auth::microsoft::{
    Dependencies, MicrosoftOAuthSignIn, MicrosoftTokenProvider, MicrosoftTokenSource, OAuthOptions,
    ProviderOptions,
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

/// The Azure CLI's public client ID (Microsoft first-party).
pub const AZURE_CLI_CLIENT_ID: &str = "04b07795-8ddb-461a-bbee-02f9e1bf7b46";
const IDENTITY_SCOPES: [&str; 3] = ["openid", "profile", "offline_access"];

fn authentication(_: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Authentication)
}

/// Where and as which app a Teams account signs in.
#[derive(Clone, Debug)]
pub struct OAuthConfig {
    pub tenant: TenantId,
    /// A Microsoft public client ID; defaults to [`AZURE_CLI_CLIENT_ID`].
    pub client_id: String,
    /// Separates this app's stored credentials from other auth-sdk users.
    pub namespace: String,
    /// Private directory for auth-sdk's advisory locks (no credentials).
    pub coordination_dir: PathBuf,
}

impl OAuthConfig {
    pub fn new(tenant: TenantId, coordination_dir: impl Into<PathBuf>) -> Self {
        Self {
            tenant,
            client_id: AZURE_CLI_CLIENT_ID.into(),
            namespace: "teams".into(),
            coordination_dir: coordination_dir.into(),
        }
    }

    /// auth-sdk options for one audience. Graph and IC3 only.
    pub fn options(&self, audience: Audience) -> Result<OAuthOptions> {
        if !matches!(audience, Audience::Graph | Audience::Ic3) {
            return Err(Error::new(ErrorCode::Unsupported));
        }
        let placeholder = Account::new(self.tenant.clone(), UserId::new("unused")?);
        let resource = audience.resource(&placeholder);
        let mut scopes: Vec<String> = IDENTITY_SCOPES.map(String::from).to_vec();
        scopes.push(format!("{resource}/.default"));
        let options = OAuthOptions {
            namespace: self.namespace.clone(),
            authority: format!("https://login.microsoftonline.com/{}", self.tenant.as_str()),
            client_id: self.client_id.clone(),
            scopes,
            target: resource.clone(),
            resource: None,
            coordination_dir: self.coordination_dir.clone(),
        };
        options
            .validate()
            .map_err(|_| Error::new(ErrorCode::Configuration))?;
        Ok(options)
    }

    /// Starts an interactive sign-in for `audience` (browser, or device code
    /// as a fallback). `expected` pins the account when re-authenticating.
    /// The caller drives `begin_browser` or `begin_device`, then `wait`.
    pub fn sign_in(
        &self,
        audience: Audience,
        expected: Option<&Account>,
        timeout: Duration,
    ) -> Result<MicrosoftOAuthSignIn> {
        MicrosoftOAuthSignIn::new(self.options(audience)?, expected.map(to_auth), timeout)
            .map_err(|_| Error::new(ErrorCode::Configuration))
    }
}

fn to_auth(account: &Account) -> auth::Account {
    auth::Account {
        id: account.user.as_str().to_ascii_lowercase(),
        tenant: account.tenant.as_str().to_ascii_lowercase(),
    }
}

/// Converts the account a completed sign-in verified (ID token `oid` and `tid`).
pub fn account_from_sign_in(account: &auth::Account) -> Result<Account> {
    Ok(Account::new(
        TenantId::new(&account.tenant)?,
        UserId::new(&account.id)?,
    ))
}

/// A [`TokenProvider`] over a stored OAuth sign-in, for one account and one
/// audience. Missing or revoked credentials fail with `Authentication`; the
/// caller then runs [`OAuthConfig::sign_in`] again. Never starts a sign-in.
pub struct OAuthCredentials {
    provider: MicrosoftTokenProvider,
    account: Account,
    audience: Audience,
    resource: String,
}

impl OAuthCredentials {
    pub fn new(config: &OAuthConfig, account: Account, audience: Audience) -> Result<Self> {
        Self::build(config, account, audience, None)
    }

    /// Trusted dependency injection for tests and hosts.
    pub fn with_dependencies(
        config: &OAuthConfig,
        account: Account,
        audience: Audience,
        dependencies: Arc<Dependencies>,
    ) -> Result<Self> {
        Self::build(config, account, audience, Some(dependencies))
    }

    fn build(
        config: &OAuthConfig,
        account: Account,
        audience: Audience,
        dependencies: Option<Arc<Dependencies>>,
    ) -> Result<Self> {
        if !account
            .tenant
            .as_str()
            .eq_ignore_ascii_case(config.tenant.as_str())
        {
            return Err(Error::new(ErrorCode::Configuration));
        }
        let options = config.options(audience)?;
        let resource = options.target.clone();
        let source = MicrosoftTokenSource::OAuth {
            options,
            account: to_auth(&account),
        };
        let options = ProviderOptions::new(source, auth::Refresh::Auto);
        let provider = match dependencies {
            Some(d) => MicrosoftTokenProvider::with_dependencies(options, d),
            None => MicrosoftTokenProvider::new(options),
        }
        .map_err(|_| Error::new(ErrorCode::Configuration))?;
        Ok(Self {
            provider,
            account,
            audience,
            resource,
        })
    }

    pub fn account(&self) -> &Account {
        &self.account
    }
}

#[async_trait]
impl TokenProvider for OAuthCredentials {
    async fn acquire(
        &self,
        account: &Account,
        audience: Audience,
        force_refresh: bool,
    ) -> Result<AccessToken> {
        if account != &self.account || audience != self.audience {
            return Err(Error::new(ErrorCode::Authentication));
        }
        let ctx = OperationContext::default();
        let token = self
            .provider
            .get_token(force_refresh, &ctx.cancellation)
            .await
            .map_err(authentication)?;
        let expected = to_auth(&self.account);
        if token.source != "oauth"
            || token.target != self.resource
            || !token.account.id.eq_ignore_ascii_case(&expected.id)
            || !token.account.tenant.eq_ignore_ascii_case(&expected.tenant)
        {
            return Err(Error::new(ErrorCode::Authentication));
        }
        Ok(AccessToken {
            account: self.account.clone(),
            audience,
            expires_at: UNIX_EPOCH
                .checked_add(Duration::from_millis(token.expires_at))
                .ok_or_else(|| Error::new(ErrorCode::Authentication))?,
            secret: token.access_token.expose().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use auth::microsoft::{CliOutput, CliRunner, HttpResponse, HttpTransport};
    use auth::{Clock, CredentialStore, Secret};
    use std::sync::Mutex;

    const TENANT: &str = "00000000-0000-0000-0000-000000000001";
    const OBJECT: &str = "00000000-0000-0000-0000-000000000002";

    fn account() -> Account {
        Account::new(TenantId::new(TENANT).unwrap(), UserId::new(OBJECT).unwrap())
    }
    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    #[derive(Default)]
    struct Fake {
        reads: Mutex<Vec<String>>,
        requests: Mutex<Vec<String>>,
    }
    impl Clock for Fake {
        fn now_ms(&self) -> u64 {
            auth::SystemClock.now_ms()
        }
    }
    impl CredentialStore for Fake {
        fn read(&self, key: &str) -> auth::Result<Option<Secret>> {
            self.reads.lock().unwrap().push(key.into());
            Ok(None)
        }
        fn write(&self, _: &str, _: &Secret) -> auth::Result<()> {
            panic!("nothing to persist without a sign-in")
        }
        fn delete(&self, _: &str) -> auth::Result<()> {
            Ok(())
        }
    }
    #[async_trait]
    impl HttpTransport for Fake {
        async fn request(
            &self,
            url: &str,
            _: Option<&[(String, String)]>,
        ) -> auth::Result<HttpResponse> {
            self.requests.lock().unwrap().push(url.into());
            panic!("no network before a stored credential exists")
        }
    }
    #[async_trait]
    impl CliRunner for Fake {
        async fn run(&self, _: &[String]) -> auth::Result<CliOutput> {
            panic!("OAuth never runs the Azure CLI")
        }
    }
    fn dependencies(fake: &Arc<Fake>) -> Arc<Dependencies> {
        Arc::new(Dependencies {
            clock: fake.clone(),
            store: fake.clone(),
            http: fake.clone(),
            cli: fake.clone(),
        })
    }

    #[test]
    fn options_use_the_first_party_client_identity_scopes_and_resource() {
        let dir = private_dir();
        let config = OAuthConfig::new(TenantId::new(TENANT).unwrap(), dir.path());
        let ic3 = config.options(Audience::Ic3).unwrap();
        assert_eq!(ic3.client_id, AZURE_CLI_CLIENT_ID);
        assert_eq!(
            ic3.authority,
            format!("https://login.microsoftonline.com/{TENANT}")
        );
        assert_eq!(ic3.target, "https://ic3.teams.office.com");
        for scope in [
            "openid",
            "profile",
            "offline_access",
            "https://ic3.teams.office.com/.default",
        ] {
            assert!(ic3.scopes.iter().any(|s| s == scope), "{scope}");
        }
        let graph = config.options(Audience::Graph).unwrap();
        assert!(graph
            .scopes
            .iter()
            .any(|s| s == "https://graph.microsoft.com/.default"));
        assert_eq!(
            config.options(Audience::TeamsMcp).unwrap_err().code,
            ErrorCode::Unsupported
        );
        // auth-sdk needs a tenant UUID and an absolute coordination directory.
        let bad = OAuthConfig::new(TenantId::new("contoso").unwrap(), dir.path());
        assert_eq!(
            bad.options(Audience::Ic3).unwrap_err().code,
            ErrorCode::Configuration
        );
        let relative = OAuthConfig::new(TenantId::new(TENANT).unwrap(), "relative");
        assert_eq!(
            relative.options(Audience::Ic3).unwrap_err().code,
            ErrorCode::Configuration
        );
        assert!(config
            .sign_in(Audience::Ic3, Some(&account()), Duration::from_secs(60))
            .is_ok());
    }

    #[tokio::test]
    async fn credentials_are_pinned_to_one_account_and_audience() {
        let dir = private_dir();
        let config = OAuthConfig::new(TenantId::new(TENANT).unwrap(), dir.path());
        let fake = Arc::new(Fake::default());
        let other_tenant = Account::new(
            TenantId::new("00000000-0000-0000-0000-000000000009").unwrap(),
            UserId::new(OBJECT).unwrap(),
        );
        assert!(OAuthCredentials::with_dependencies(
            &config,
            other_tenant,
            Audience::Ic3,
            dependencies(&fake)
        )
        .is_err());
        let credentials = OAuthCredentials::with_dependencies(
            &config,
            account(),
            Audience::Ic3,
            dependencies(&fake),
        )
        .unwrap();
        let other_user = Account::new(
            TenantId::new(TENANT).unwrap(),
            UserId::new("00000000-0000-0000-0000-000000000003").unwrap(),
        );
        for (who, audience) in [(other_user, Audience::Ic3), (account(), Audience::Graph)] {
            let error = credentials
                .acquire(&who, audience, false)
                .await
                .err()
                .unwrap();
            assert_eq!(error.code, ErrorCode::Authentication);
        }
        assert!(
            fake.reads.lock().unwrap().is_empty(),
            "rejected before reading the store"
        );
    }

    #[tokio::test]
    async fn missing_sign_in_is_an_authentication_error_without_network() {
        let dir = private_dir();
        let config = OAuthConfig::new(TenantId::new(TENANT).unwrap(), dir.path());
        let fake = Arc::new(Fake::default());
        let credentials = OAuthCredentials::with_dependencies(
            &config,
            account(),
            Audience::Ic3,
            dependencies(&fake),
        )
        .unwrap();
        let error = credentials
            .acquire(&account(), Audience::Ic3, false)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::Authentication);
        assert_eq!(fake.reads.lock().unwrap().len(), 1);
        assert!(fake.requests.lock().unwrap().is_empty());
        // Graph and IC3 share one stored sign-in: the store key ignores the resource.
        let graph = OAuthCredentials::with_dependencies(
            &config,
            account(),
            Audience::Graph,
            dependencies(&fake),
        )
        .unwrap();
        let _ = graph.acquire(&account(), Audience::Graph, false).await;
        let reads = fake.reads.lock().unwrap();
        assert_eq!(reads[0], reads[1]);
    }
}
