#!/bin/sh
# Run from the repository root, after building the demo bundles.
set -eu
version=$(awk '/^m_EditorVersion:/ {print $2}' harness/unity/ProjectSettings/ProjectVersion.txt)
editor=${UNITY_EDITOR:-/Applications/Unity/Hub/Editor/$version/Unity.app/Contents/MacOS/Unity}
cargo build -q -p bundle-fairy-cli
project=$(mktemp -d "$PWD/target/reconstruction.XXXXXX")
echo "Unity project and images: $project"
cp -R harness/unity/Packages harness/unity/ProjectSettings "$project/"
mkdir -p "$project/Assets/Editor"
cp harness/reconstruction/Compare.cs "$project/Assets/Editor/"
cp harness/urp/Assets/Shaders/BiRP_*.shader "$project/Assets/"
for platform in pc quest; do
    for index in 0 1 2; do
        target/debug/bundle-fairy shaderlab "target/urp-demo/birp-$platform.bundle" \
            --unity --shader-index "$index" -o "$project/Assets/$platform$index.shader"
    done
done
status=0
"$editor" -batchmode -quit -projectPath "$project" -executeMethod Compare.Run \
    -logFile "$project/editor.log" || status=$?
grep '^COMPARE ' "$project/editor.log"
exit "$status"
