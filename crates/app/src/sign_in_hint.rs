//! Whose sign-in the first Teams page names to Microsoft.

use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::Arc;
use std::sync::Mutex;

use state::account_context::{AccountContext, TeamsContext};
#[cfg(any(windows, target_os = "macos"))]
use store::account::Account;

const META_EMAIL: &str = "me_email";
const META_UPN: &str = "me_upn";
pub const META_USER_ID: &str = "me_user_id";

fn is_guest_upn(value: &str) -> bool {
    value.to_ascii_lowercase().contains("#ext#@")
}

/// Whose sign-in the Teams start URLs name: the account the app is signed in as. Until the first
/// sign-in it is the email typed at the cold-start prompt, so Microsoft does not ask for it again.
/// A cache that knows its user means the app has signed in, perhaps as another account, and a
/// cache that cannot be read may know one: both name nobody rather than the typed email.
pub fn login_hint<E>(
    meta: &impl Fn(&str) -> Result<Option<String>, E>,
    typed_email: &TypedEmail,
) -> Option<String> {
    let known = |key: &str| meta(key).map(|value| value.filter(|value| !value.is_empty()));
    let upn = known(META_UPN).ok().flatten();
    if upn.as_deref().is_some_and(|name| !is_guest_upn(name)) {
        return upn;
    }
    match known(META_EMAIL) {
        Ok(Some(email)) => return (!is_guest_upn(&email)).then_some(email),
        // A guest UPN identifies a known account, even if its mailbox is missing.
        Ok(None) if upn.is_some() => return None,
        Ok(None) => {}
        Err(_) => return None,
    }
    match known(META_USER_ID) {
        Ok(None) => typed_email.get(),
        Ok(Some(_)) | Err(_) => None,
    }
}

/// Whose sign-in a start without a browser names, by the same rules.
#[cfg(any(windows, target_os = "macos"))]
pub fn start_hint(
    account: &Account,
    context: TeamsContext,
    store: Arc<store::Store>,
    in_guest_org: bool,
) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
    let path = AccountContext::path(account);
    if context == TeamsContext::Personal {
        let context = path.map(|path| AccountContext::load(&path));
        return Arc::new(move || {
            let context = context.as_ref()?;
            state::personal_sync::login_hint(&store, context)
        });
    }
    let typed_email = TypedEmail::new(path, context, in_guest_org);
    Arc::new(move || login_hint(&|key: &str| store.meta(key), &typed_email))
}

/// The email typed at the cold-start prompt, for as long as it may name the sign-in.
pub struct TypedEmail {
    email: Mutex<Option<String>>,
    #[cfg_attr(windows, allow(dead_code))]
    context_path: Option<PathBuf>,
}

impl TypedEmail {
    /// Empty outside the work path's home org: a personal start has its own rule
    /// (`personal_sync::login_hint`), and the app enters a guest org only after it has signed in.
    pub fn new(
        context_path: Option<PathBuf>,
        context: TeamsContext,
        in_guest_org: bool,
    ) -> TypedEmail {
        let context_path = context_path.filter(|_| context == TeamsContext::Work && !in_guest_org);
        let email = context_path.as_deref().and_then(|path| {
            let account_context = AccountContext::load(path);
            account_context.typed_email().map(str::to_owned)
        });
        TypedEmail {
            email: Mutex::new(email),
            context_path,
        }
    }

    pub fn get(&self) -> Option<String> {
        self.email.lock().ok().and_then(|email| email.clone())
    }

    /// A finished sign-in may have ended in another account. This run forgets the email even
    /// when the file cannot be written; the next start then reads it once more.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn forget(&self) {
        self.forget_with(AccountContext::forget_typed_email);
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn forget_with(&self, forget_in_file: impl FnOnce(&Path) -> std::io::Result<()>) {
        let held = self.email.lock().ok().and_then(|mut email| email.take());
        if held.is_some()
            && let Some(path) = self.context_path.as_deref()
            && let Err(error) = forget_in_file(path)
        {
            log::warn!("Could not forget the email typed at the first start: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(cache: &[(&str, &str)], typed_email: &TypedEmail) -> Option<String> {
        let meta = |key: &str| {
            let found = cache.iter().find(|(name, _)| *name == key);
            Ok::<_, ()>(found.map(|(_, value)| (*value).to_owned()))
        };
        login_hint(&meta, typed_email)
    }

    fn typed_context() -> AccountContext {
        AccountContext {
            context: TeamsContext::Work,
            account_key: "ada@contoso.example".to_owned(),
            personal_account: None,
        }
    }

    #[test]
    fn guest_sign_in_uses_only_the_guests_mailbox() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("account-context.json");
        typed_context().save(&path).unwrap();
        let typed = TypedEmail::new(Some(path), TeamsContext::Work, false);
        for upn in [
            "guest_other.example#EXT#@org.example",
            "guest_other.example#ext#@org.example",
        ] {
            assert_eq!(
                hint(
                    &[(META_UPN, upn), (META_EMAIL, "guest@other.example")],
                    &typed
                )
                .as_deref(),
                Some("guest@other.example")
            );
            assert_eq!(hint(&[(META_UPN, upn)], &typed), None);
            assert_eq!(hint(&[(META_UPN, upn), (META_EMAIL, upn)], &typed), None);
        }
    }

    #[test]
    fn the_typed_email_names_the_sign_in_until_the_cache_knows_its_user() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = |context, in_guest_org| {
            TypedEmail::new(Some(context_path.clone()), context, in_guest_org)
        };
        let work = typed_email(TeamsContext::Work, false);

        assert_eq!(hint(&[], &work).as_deref(), Some("ada@contoso.example"));
        assert_eq!(hint(&[(META_USER_ID, "user-ada")], &work), None);
        assert_eq!(
            hint(&[(META_EMAIL, "")], &work).as_deref(),
            Some("ada@contoso.example")
        );
        assert_eq!(
            hint(&[(META_EMAIL, "grace@contoso.example")], &work).as_deref(),
            Some("grace@contoso.example")
        );
        assert_eq!(
            hint(
                &[
                    (META_EMAIL, "grace.hopper@contoso.example"),
                    (META_UPN, "ghopper@contoso.example"),
                ],
                &work
            )
            .as_deref(),
            Some("ghopper@contoso.example")
        );
        assert_eq!(
            hint(
                &[(META_EMAIL, "grace.hopper@contoso.example"), (META_UPN, ""),],
                &work
            )
            .as_deref(),
            Some("grace.hopper@contoso.example")
        );
        assert_eq!(hint(&[], &typed_email(TeamsContext::Work, true)), None);
        assert_eq!(hint(&[], &typed_email(TeamsContext::Personal, false)), None);
        assert_eq!(
            hint(&[], &TypedEmail::new(None, TeamsContext::Work, false)),
            None
        );
    }

    #[test]
    fn a_cache_that_cannot_be_read_names_nobody() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = TypedEmail::new(Some(context_path), TeamsContext::Work, false);

        let unreadable = |_: &str| Err::<Option<String>, ()>(());
        assert_eq!(login_hint(&unreadable, &typed_email), None);
        let only_the_email_reads = |key: &str| match key {
            META_EMAIL => Ok::<Option<String>, ()>(None),
            _ => Err(()),
        };
        assert_eq!(login_hint(&only_the_email_reads, &typed_email), None);
        assert_eq!(typed_email.get().as_deref(), Some("ada@contoso.example"));
    }

    #[test]
    fn a_finished_sign_in_forgets_the_typed_email_even_when_the_file_stays() {
        let folder = tempfile::tempdir().unwrap();
        let context_path = folder.path().join("account-context.json");
        typed_context().save(&context_path).unwrap();
        let typed_email = || TypedEmail::new(Some(context_path.clone()), TeamsContext::Work, false);

        let unwritable = typed_email();
        unwritable.forget_with(|_| Err(std::io::Error::other("read-only")));
        assert_eq!(hint(&[], &unwritable), None);

        // The next start reads the email once more, until a write lands.
        let next_start = typed_email();
        assert_eq!(
            hint(&[], &next_start).as_deref(),
            Some("ada@contoso.example")
        );
        next_start.forget();
        assert_eq!(hint(&[], &next_start), None);
        assert_eq!(hint(&[], &typed_email()), None);
        assert_eq!(
            AccountContext::load(&context_path),
            AccountContext {
                context: TeamsContext::Work,
                account_key: String::new(),
                personal_account: None,
            }
        );
    }
}
