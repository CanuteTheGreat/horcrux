#!/bin/bash
# TestFlight / App Store lane of the iOS app, behind a switch, so it skips cleanly until the Apple Developer Program
# account exists (docs/design/horcrux-console.md, "Apple enrollment checklist"):
#   repo variable IOS_UPLOAD = off (default) | testflight | testflight+metadata
#   secrets APPLE_TEAM_ID, ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_P8 (the App Store Connect API key, .p8 contents)
# testflight: signed Release archive (automatic signing with the API key) exported with destination upload, i.e.
# straight into TestFlight. +metadata: also the store listing and screenshots (fastlane deliver, never submits).
#   ci/ios/appstore-upload.sh <derivedDataPath> <outdir> [screenshots dir]
set -euo pipefail
DD=$1; OUT=$2; SHOTS=${3:-}
HERE=$(cd "$(dirname "$0")/../.." && pwd)
IOS=$HERE/horcrux-ios
mode=${IOS_UPLOAD:-off}
missing=()
for v in APPLE_TEAM_ID ASC_KEY_ID ASC_ISSUER_ID ASC_KEY_P8; do [ -n "${!v:-}" ] || missing+=("$v"); done
case "$mode" in
  off|"")
    echo "IOS-UPLOAD: skipped: the switch (repo variable IOS_UPLOAD) is off. Without an Apple Developer Program"
    echo "account nothing can go to TestFlight or the App Store; see the Apple enrollment checklist."
    [ ${#missing[@]} -eq 0 ] && echo "IOS-UPLOAD: note: the credentials are set; set IOS_UPLOAD=testflight to upload."
    exit 0 ;;
  testflight|testflight+metadata) ;;
  *) echo "IOS-UPLOAD: unknown IOS_UPLOAD value '$mode' (off | testflight | testflight+metadata)"; exit 1 ;;
esac
if [ ${#missing[@]} -gt 0 ]; then
  echo "IOS-UPLOAD: FAILED: IOS_UPLOAD=$mode but these secrets are missing: ${missing[*]}"
  exit 1
fi
mkdir -p "$OUT"
KEY=$(mktemp -d)/AuthKey_$ASC_KEY_ID.p8
trap 'rm -f "$KEY"' EXIT
printf '%s\n' "$ASC_KEY_P8" > "$KEY"
chmod 600 "$KEY"
AUTH=(-allowProvisioningUpdates -authenticationKeyPath "$KEY" -authenticationKeyID "$ASC_KEY_ID"
      -authenticationKeyIssuerID "$ASC_ISSUER_ID")
BUILD=${GITHUB_RUN_NUMBER:-1}
xcodebuild archive -project "$IOS/HorcruxConsole.xcodeproj" -scheme HorcruxConsole -configuration Release \
  -destination 'generic/platform=iOS' -archivePath "$OUT/HorcruxConsole.xcarchive" -derivedDataPath "$DD/release" \
  DEVELOPMENT_TEAM="$APPLE_TEAM_ID" CURRENT_PROJECT_VERSION="$BUILD" "${AUTH[@]}" | tail -20
sed "s/__APPLE_TEAM_ID__/$APPLE_TEAM_ID/" "$IOS/fastlane/ExportOptions.plist" > "$OUT/ExportOptions.plist"
xcodebuild -exportArchive -archivePath "$OUT/HorcruxConsole.xcarchive" -exportOptionsPlist "$OUT/ExportOptions.plist" \
  -exportPath "$OUT/export" "${AUTH[@]}" | tail -20
echo "IOS-UPLOAD: build $BUILD uploaded to App Store Connect (TestFlight processing takes a few minutes)"
if [ "$mode" = "testflight+metadata" ]; then
  if [ -n "$SHOTS" ] && [ -d "$SHOTS" ]; then
    # deliver wants screenshots/<locale>/; the CI run's App Store shots (light) replace the committed ones
    mkdir -p "$IOS/fastlane/screenshots/en-US"
    cp "$SHOTS"/*-light-*.png "$IOS/fastlane/screenshots/en-US/" 2>/dev/null || true
  fi
  # App Review demo node + account come from secrets (the repository is public): HXC_REVIEW_NODE / _USER / _PASSWORD
  RV=$(mktemp -d)
  cp -R "$IOS/fastlane/metadata" "$RV/metadata"
  if [ -n "${HXC_REVIEW_NODE:-}" ] && [ -n "${HXC_REVIEW_USER:-}" ] && [ -n "${HXC_REVIEW_PASSWORD:-}" ]; then
    printf "%s\n" "$HXC_REVIEW_USER" > "$RV/metadata/review_information/demo_user.txt"
    printf "%s\n" "$HXC_REVIEW_PASSWORD" > "$RV/metadata/review_information/demo_password.txt"
    printf "\nDemo node: %s\n" "$HXC_REVIEW_NODE" >> "$RV/metadata/review_information/notes.txt"
  else
    echo "IOS-UPLOAD: warning: HXC_REVIEW_NODE/USER/PASSWORD not set; the review information has no demo account"
  fi
  command -v fastlane >/dev/null || brew install fastlane >/dev/null
  (cd "$IOS" && ASC_KEY_PATH="$KEY" fastlane metadata metadata_path:"$RV/metadata")
  echo "IOS-UPLOAD: store listing and screenshots updated (not submitted for review)"
fi
