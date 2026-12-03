# App Store Connect "App Privacy" answers (Horcrux Console for iOS/iPadOS)

Enter these in App Store Connect > the app > App Privacy. They match `HorcruxConsole/PrivacyInfo.xcprivacy` and
docs/PRIVACY.md ("Horcrux Console for iOS and iPadOS"); change all three together.

- Privacy policy URL: https://errant.solutions/privacy (section "Horcrux Console"; the same text as docs/PRIVACY.md,
  also at https://horcrux.errant.solutions/docs/privacy/). Verify the section is live before submitting.
- "Do you or your third-party partners collect data from this app?" **No, we do not collect data from this app.**

Why that is the right answer (Apple: "collect" = transmitted off the device in a way the developer or a partner can
access): the app sends the user name, password, typed keys, pointer and gamepad input only to the Horcrux node the user
enters (the user's own server), never to the developer or anyone else. There is no analytics, crash reporting,
advertising, account or third-party SDK. Stored on the device only: recent node addresses and user names, trusted
certificate fingerprints (Keychain), touch-mode and data-saver switches.

Result shown on the store page: "Data Not Collected".

## Privacy manifest (`HorcruxConsole/PrivacyInfo.xcprivacy`)

NSPrivacyTracking false, no tracking domains, no collected data types. Required-reason APIs: UserDefaults `CA92.1`
(recent nodes, switches), SystemBootTime `35F9.1` (monotonic clock for gesture timing/latency; Rust std and Swift),
FileTimestamp `C617.1` (Rust std `fstat` inside the app container). Third-party code: only the statically linked Rust
core (rustls, aws-lc/ring, WebRTC stack, tokio); none collects data. If App Store Connect mails an ITMS-91053 for
another category after an upload, add it here and in the manifest together.

## Age rating (`app_rating_config.json`)

All content descriptors None; no gambling, no unrestricted web access (the app opens only the user's node), no
user-generated content or messaging, no advertising. Result: 4+. Category: Utilities (secondary Developer Tools).
Apple's newer age-rating form (in-app controls, capabilities, medical, age assurance) is answered No throughout;
deliver sends the same answers from the JSON, check the form once after the first upload.

## Export compliance (owner attestation, not preset)

Facts for the answers: the app's only encryption is TLS (HTTPS, WebSocket) and WebRTC DTLS-SRTP to the user's own node,
no proprietary or custom algorithms, no encryption of user files. The client core uses its own statically linked
rustls/aws-lc/ring instead of (not only) the OS's TLS, so Apple's question "standard encryption algorithms instead of,
or in addition to, using or accessing the encryption in Apple's operating system" is answered **Yes**; it is
exempt-type (standard protocols for authentication and secure communication; the source is public). The
`ITSAppUsesNonExemptEncryption` Info.plist key is deliberately NOT set by agents (ci/ios/check-ios.py enforces
that): it is the owner's legal attestation. After the first upload the owner answers the export questionnaire in App
Store Connect (or sets the key and, where Apple asks, the annual BIS self-classification) and records the result here.
