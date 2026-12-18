# Horcrux Console for iPhone and iPad

The native iOS/iPadOS client of the Horcrux Console (phase C7 of [docs/design/horcrux-console.md](../docs/design/horcrux-console.md)).

| path | what |
|---|---|
| `HorcruxConsoleKit/` | Swift package with everything that is not UI: the wire format of the console's data channels, the touch model (same gestures and node settings as the web client), soft/hardware keyboard mapping, gamepad state, data saver, the node API (sign-in with second factor, VM list, console status, certificate pinning), H.264 framing and the VideoToolbox decoder, the transport protocol and a synthetic node for tests. Builds and tests on Linux too. |
| `HorcruxConsole/` | the SwiftUI app: connection screen, VM list, console screen (AVSampleBufferDisplayLayer, touches, iPad pointer, UIKeyInput keyboard + key bar, hardware keys, on-screen and physical gamepads, NWPathMonitor data saver, pointer lock for the gaming profile, `horcrux-console://` links), `CoreTransport` (the console session through the shared Rust client core, Opus audio through AudioToolbox), privacy manifest, icon |
| `HorcruxConsoleUITests/` | XCUITest journeys on the Simulator against a real node and the synthetic node (ci/ios/run-ui-tests.sh) |
| `Generated/` | not committed: the Rust core for iOS (static libraries, uniffi Swift bindings, the XcodeGen part `core.yml`) from `ci/ios/build-core.sh` |
| `project.yml` | XcodeGen spec; the `.xcodeproj` is generated, not committed |
| `fastlane/` | App Store Connect material: store listing (`metadata/`), screenshots, age rating, App Privacy answers, export options, the metadata lane |
| `Config/Version.xcconfig` | app version (= the Horcrux release; ci/ios/check-ios.py checks) |

## Build

On a Mac with Xcode 16 or newer, [XcodeGen](https://github.com/yonaskolb/XcodeGen) and rustup
(`brew install xcodegen rustup`), from the repository root:

```
ci/ios/build-core.sh          # the shared Rust client core for device + simulator, Swift bindings (horcrux-ios/Generated)
cd horcrux-ios
xcodegen generate
open HorcruxConsole.xcodeproj
```

Run `ci/ios/build-core.sh` again after a change under `crates/horcrux-console-client` or `crates/horcrux-console-ffi`.

Run on the Simulator as is. To run on your own iPhone or iPad without the Apple Developer Program: Xcode >
Settings > Accounts > add your Apple ID (a free "Personal Team"), pick that team under Signing & Capabilities, and
change the bundle identifier to one of your own (free teams cannot use `solutions.errant.horcrux.console`). The app
then runs for 7 days before Xcode has to install it again; that limit, and no TestFlight or App Store, are what the
free provisioning cannot lift.

Kit tests without a Mac: `cd HorcruxConsoleKit && swift test` (any Linux with Swift 6, e.g. the `swift:6.2-noble` image).

## Status

The console transport is the shared Rust client core (`crates/horcrux-console-ffi`: the same session, signalling and
WebRTC code as the desktop and Android apps), linked as the `HorcruxClientCore` module. Distribution: free provisioning
(above) and the mobile web client until the Apple Developer Program account exists; the app is kept App Store-ready.
See the design doc's "C7 status" and "Apple enrollment checklist".

## Submission checklist (after the Apple Developer Program enrollment)

Ready in the repository (checked by `ci/ios/check-ios.py` on every push): bundle id `solutions.errant.horcrux.console`,
version `Config/Version.xcconfig` (MARKETING_VERSION = the Horcrux release, build number = the Forgejo run number),
icon (1024 px, no alpha), Info.plist strings (local network, URL scheme), privacy manifest, store listing
(`fastlane/metadata/`), screenshots (`fastlane/screenshots/en-US/`: iPhone 6.9" and iPad 13", light), age rating
(`fastlane/app_rating_config.json`), App Privacy answers and export-compliance facts (`fastlane/app-privacy.md`),
review notes (`fastlane/metadata/review_information/`).

Owner only (Apple ID, 2FA, payment, legal attestations):
1. Enroll in the Apple Developer Program (payment) and accept the Free Apps agreement in App Store Connect > Business.
2. Register the explicit App ID `solutions.errant.horcrux.console` (no capabilities), create the app in App Store
   Connect (iOS, "Horcrux Console", English U.S., SKU `horcrux-console-ios`), generate an Admin App Store Connect API
   key (Users and Access > Integrations), and drop team id, key id, issuer id and the .p8 for the agents.
3. App Review contact phone number (Apple requires one; not committed), and the export-compliance attestation
   (`fastlane/app-privacy.md`, "Export compliance").
4. Press "Submit for Review" (agents never submit) and answer App Review if it asks anything.

Then the agents:
1. Store the repository secrets APPLE_TEAM_ID, ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_P8, and the review demo node
   secrets HXC_REVIEW_NODE / HXC_REVIEW_USER / HXC_REVIEW_PASSWORD (same demo node approach as the Android Play review:
   address and account kept in the maintainers private state, never in the repository).
2. Set the repository variable IOS_UPLOAD=testflight and dispatch `ios-app.yml` on main: signed Release archive,
   export straight to TestFlight (`ci/ios/appstore-upload.sh`); internal testers need no review.
3. Set IOS_UPLOAD=testflight+metadata and dispatch again: `fastlane metadata` sends the listing, the screenshots, the
   age rating and the review information with the demo account (never submits for review).
4. Verify the TestFlight build on a device, finish App Privacy per `fastlane/app-privacy.md`, tell the owner it is ready.

## CI

`.forgejo/workflows/ios-app.yml`: static checks and Kit tests on Linux; on the macOS lane (`macos-xcode-arm64`) the
Rust core, Simulator tests, the UI journeys (Release build, iPhone and iPad) against a real node with a running VM,
App Store screenshots and an unsigned Release archive; the TestFlight upload lane skips until the Apple Developer
Program account exists (design doc, "Apple enrollment checklist"). The test node: `ci/ios/qa-node-provision.sh` (on the
node) and the repository secrets HXC_QA_NODE, HXC_QA_USER, HXC_QA_PASSWORD; `ci/ios/qa-node.py` creates and starts its
VM when needed.


For the clipboard, resize and Files journey, set the `HXC_QA_MOBILE_IMAGE` repository secret to the
path of a disposable Debian test disk on the QA node. Build that disk with `HXL_MOBILE=1 python3
ci/linux-test-image.py <out.qcow2>`. Enable guest capture for the desktop profile and configure the
guest tools CD on the QA node. The workflow imports the disk into a fresh VM for the run and removes
the VM on exit. Set `require_mobile=true` when dispatching `ios-app.yml` to require both simulator
proofs.
