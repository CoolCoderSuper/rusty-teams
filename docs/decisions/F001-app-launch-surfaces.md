---
status: proposed
date: 2026-12-14
---

# ADR F001: Launch personal apps from Teams definitions

## Context

A personal installation can be listed without a static tab. Chat app definitions depend on the conversation. A Teams launcher opens the client and a provider website may refuse framing.

## Decision

Populate Apps from the Teams web launcher's aggregated entitlements request with `appbarview=userpinned`. Include installed entries with a personal desktop or web tab or a personal bot. Keep meeting, channel and compose-only extensions out of the [personal apps list](https://support.microsoft.com/en-us/teams/apps-service/find-teams-and-personal-apps-in-microsoft-teams). Prefer explicit installations over permanent aliases. Keep the last successful list for the current account and organization during refresh. Chat bot discovery and personal tab lookups have separate scopes.

Follow the [personal app tab order](https://learn.microsoft.com/en-us/microsoftteams/platform/tabs/how-to/create-personal-tab#reorder-tabs). A personal bot defaults to its existing one-on-one conversation unless the manifest explicitly places `conversations` after a content tab. Match the conversation by bot ID. Prefer a personal surface over a group-only definition with the same label.

Use [Teams tab context](https://learn.microsoft.com/en-us/microsoftteams/platform/concepts/tabs/tabs-context) to resolve an installed tab's URL template. Keep the host session and account context consistent with the TeamsJS replies. Use the configured content URL for channel tabs. Where the installed static page lies outside the domains listed for dialogs, check the exact app ID, page ID and HTTPS URL again against the current catalog definition. That route has no application token grant. Resolve a tenant site placeholder only from the signed-in SharePoint site after verifying the matching Microsoft-owned template and redirect. App names and links supplied by a caller cannot select an arbitrary website.

Load the [manifest content URL in a TeamsJS iframe](https://learn.microsoft.com/en-us/microsoftteams/platform/tabs/what-are-tabs?tabs=personal) for personal tabs, including Office UniHost tabs. Preserve the host suffix and launch parameters. Microsoft-owned, full-trust tabs on trusted Microsoft origins can request the current user profile. This does not authorize a token for a different audience.

If the tab reports initialization failure, show the error and offer a retry. For an installed full-trust Office UniHost route, an explicit “Open app website” action can use the corresponding Microsoft 365 web launch URL. Forward the work account hint once to the matching product home. Never switch to a website automatically.

The Microsoft-owned personal file browser uses a templated SharePoint authority. Resolve the signed-in user's drive through Graph, validate its personal site path, then substitute the domain and path in the installed file browser template. Preserve the Teams view and scenario parameters. Never treat the template as a token audience.

Teams can publish a Loop component as a FluidAutoEmbedLink in message HTML, even with no attachment. Render an inline viewer for explicit SharePoint component links. Ignore account hints from the message. For the component's Microsoft identity request, the current account can replace the initial account selection prompt. Interactive sign-in and consent remain under Microsoft's control.

Card task links are handled separately. They can open a dialog only after the installed manifest confirms the sender, completion bot and target domain. Other web URLs supplied in link queries do not control navigation.

## Office sign-in boundary

Word and Excel request a profile and then a TeamsJS authentication.getAuthToken resource that differs from the installed SharePoint site template. The [Teams tab SSO manifest](https://learn.microsoft.com/en-us/microsoftteams/platform/tabs/how-to/authentication/tab-sso-manifest) binds a tab to its Entra application and resource. A matching client ID in another catalog entry cannot establish that binding.

The installed Microsoft 365 UniHost surface has a shared sign-in contract across products. Word, Excel and PowerPoint requested the [Microsoft 365 web application ID](https://learn.microsoft.com/en-us/microsoftteams/platform/bots/how-to/authentication/bot-sso-register-aad). Bind that single audience to Microsoft-owned full-trust personal tabs with the site template and the exact HTTPS UniHost path on m365.cloud.microsoft. The local TeamsJS host uses the existing delegated account flow. The request must contain that audience alone. Prefer a valid nested registration from the installed definition. The site template supplies no nested registration or OfficeHome audience, so this single permission remains an explicit host policy. Both paths bind the permission to the resolved page URL and check the receiving frame origin. Neither changes the manifest resource used by ordinary tab SSO. Reject other resources, including Graph. Do not infer access from the name of the app or an ID in another catalog entry.

For features such as the template gallery that request additional services, the user can explicitly choose “Use Teams host”. Retry restores the local host. This optional route keeps the original frame in the Teams web client and depends on its layout.

## Nested authentication and tab context

The personal tab launcher uses the local host by default. A successful initialization message can precede a sign-in error, so verification must also check that the expected controls appear and stay available.

Use [nested app authentication](https://learn.microsoft.com/en-us/microsoftteams/platform/concepts/authentication/nested-authentication) for installed Microsoft-owned tabs on verified HTTPS hosts with a registered redirect. Keep legacy profile access and legacy first-party scope grants limited to full-trust tabs. The legacy bot form of an API resource must match the tab host and an installed bot ID. Read webApplicationInfo.nestedAppAuthInfo from the catalog. When prefetch entries exist, accept only a matching brk-multihub redirect and a single declared default scope. The client, redirect, and allowed scopes never come from the frame. The existing account service performs sign-in, and simultaneous requests for the same resource share one operation.

The [TeamsJS communication layer](https://github.com/OfficeDev/microsoft-teams-library-js/blob/main/packages/teams-js/src/internal/communication.ts) checks the fourth initialization argument for the nested bridge. It sends nestedAppAuth.execute with a serialized MSAL request in data and expects a serialized response as the second reply argument. Support GetInitContext and silent GetToken for registered default scopes. Preserve the association between each scope and its own clientId, with webApplicationInfo.id as the fallback. The [MSAL bridge response](https://github.com/AzureAD/microsoft-authentication-library-for-js/blob/dev/lib/msal-browser/src/naa/BridgeResponseEnvelope.ts) stays in the page and is bound to the current account. No interactive consent automation or arbitrary audience forwarding. A successful startup notification alone cannot demonstrate that application data loaded.

Return the current profile, display mode, language and SharePoint context through TeamsJS. Serve settings.getSettings from the resolved page and route supported Teams app and channel links through the native launcher. The host rejects unsupported destinations. These capabilities do not cover every TeamsJS namespace.

Follow the SDK’s [page navigation](https://github.com/OfficeDev/microsoft-teams-library-js/blob/main/packages/teams-js/src/public/pages/pages.ts) and [current app navigation](https://github.com/OfficeDev/microsoft-teams-library-js/blob/main/packages/teams-js/src/public/pages/currentApp.ts) contracts. Resolve personal page IDs through the catalog and preserve subpage IDs in both template substitutions and the legacy context that TeamsJS converts into page.subPageId. Current-app calls always use the installed app ID. Ignore caller-provided website fallbacks. Reject chat and channel context on personal page requests until the corresponding installation can be resolved. Explicit configured channel tab links still use the channel lookup.

## On-demand authentication

Microsoft documents [nestedAppAuthInfo as a prefetch configuration](https://learn.microsoft.com/en-us/microsoftteams/platform/concepts/authentication/nested-authentication). The Teams web client also initializes the bridge for Microsoft-owned personal apps that provide only an Entra client ID. Require the exact installed host in validDomains and a verified cloud.microsoft origin. Bind the broker redirect to that origin and the client to the catalog ID. In this mode handle only silent, single-resource default-scope requests to Graph, Substrate and Microsoft Office services under office.net. The broker must still confirm existing delegated consent. Accept only the CP1 capability claim. Do not supply a legacy token grant or grant access to configured channel tabs through this route.

Return the active account context on bridge initialization and provide the sign-in hint via [TeamsJS context](https://learn.microsoft.com/en-us/microsoftteams/platform/tabs/how-to/access-teams-context). A successful data load in the personal tab is a separate check from the SDK startup callback.

## Inline Loop components

The meeting card uses a dedicated document view. Follow the original SharePoint sharing link with the opaque navigation parameter intact. Adding Office viewer parameters to a Fluid link caused a SharePoint redirect failure during testing. Supply the current account hint only at the matching Microsoft sign-in redirect. For a Loop document with a live editor, size the document's main region to the card and preserve its internal scrolling. This presentation depends on the document structure served by Loop. The personal app uses the standard catalog and TeamsJS path.

## Consequences

A personal tab can initialize without a selected chat. Third-party sign-on requires both the installed manifest’s Entra application ID and the exact tab host. Configured channel URLs and chat-only definitions cannot supply an audience. Opening an app home page does not execute a card action. Creating a missing bot conversation, consent flows and additional TeamsJS methods need separate handling.
