# App Store Connect "App Privacy" answers (Horcrux Console for iOS/iPadOS)

Enter these in App Store Connect > the app > App Privacy. They match `HorcruxConsole/PrivacyInfo.xcprivacy` and
docs/PRIVACY.md ("Horcrux Console for iOS and iPadOS"); change all three together.

- Privacy policy URL: https://horcrux.errant.solutions/docs/privacy/
- "Do you or your third-party partners collect data from this app?" **No, we do not collect data from this app.**

Why that is the right answer (Apple: "collect" = transmitted off the device in a way the developer or a partner can
access): the app sends the user name, password, typed keys, pointer and gamepad input only to the Horcrux node the user
enters (the user's own server), never to the developer or anyone else. There is no analytics, crash reporting,
advertising, account or third-party SDK. Stored on the device only: recent node addresses and user names, trusted
certificate fingerprints (Keychain), touch-mode and data-saver switches.

Result shown on the store page: "Data Not Collected".
