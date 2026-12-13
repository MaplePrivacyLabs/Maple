# iOS Build Troubleshooting

## arm64-sim Architecture Error

### Problem
When building for iOS simulator, you may encounter this error:
```
clang: error: version '-sim' in target triple 'arm64-apple-ios13.0-simulator-sim' is invalid
```

This happens when the Xcode project file incorrectly lists `arm64-sim` as an architecture, causing a duplicate `-sim` suffix in the target triple.

### Apple Silicon fix

From the monorepo root, inspect the [`ios-fix-arch` recipe](../../../justfile).
If the generated project has the invalid setting, run `just ios-fix-arch`
in the pinned shell. Review the resulting diff in
`apps/maple-research/frontend/src-tauri/gen/apple/maple.xcodeproj/project.pbxproj`
and rebuild for the affected simulator. Preserve `arm64-sim` directory names
in library and output paths. Check architecture settings again after project
regeneration.

### Reference

This issue is tracked in [tauri-apps/tauri#12882](https://github.com/tauri-apps/tauri/issues/12882)
