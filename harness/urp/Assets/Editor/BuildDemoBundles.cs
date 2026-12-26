using System;
using System.IO;
using UnityEditor;
using UnityEngine;
using UnityEngine.Rendering;
using UnityEngine.Rendering.Universal;

/// Builds paired BiRP and URP demo saber AssetBundles for Windows (D3D11) and Android (GLES3).
///
/// Unity -batchmode -quit -projectPath harness/urp -executeMethod BuildDemoBundles.Run
///       -urpOut target/urp-demo
public static class BuildDemoBundles
{
    const string GeneratedDir = "Assets/Generated";

    public static void Run()
    {
        try
        {
            var outDir = Path.GetFullPath(ReadArg("-urpOut") ?? Path.Combine("..", "..", "target", "urp-demo"));
            Directory.CreateDirectory(outDir);

            EnsureGeneratedAssets(out var birpPrefab, out var urpPrefab);

            BuildPair(outDir, BuildTarget.StandaloneWindows64, "pc", birpPrefab, urpPrefab);
            BuildPair(outDir, BuildTarget.Android, "quest", birpPrefab, urpPrefab);

            Debug.Log($"[BuildDemoBundles] Built 4 demo bundles in {outDir}");
        }
        catch (Exception ex)
        {
            Debug.LogError($"[BuildDemoBundles] Failed: {ex}");
            EditorApplication.Exit(1);
        }
    }

    static string ReadArg(string name)
    {
        var args = Environment.GetCommandLineArgs();
        for (var i = 0; i + 1 < args.Length; i++)
        {
            if (args[i] == name)
            {
                return args[i + 1];
            }
        }
        return null;
    }

    static void EnsureGeneratedAssets(out string birpPrefabPath, out string urpPrefabPath)
    {
        Directory.CreateDirectory(GeneratedDir);

        var texPath = $"{GeneratedDir}/DemoTex.png";
        var tex = new Texture2D(64, 64, TextureFormat.RGBA32, false);
        for (var y = 0; y < 64; y++)
        {
            for (var x = 0; x < 64; x++)
            {
                var u = x / 63f;
                var v = y / 63f;
                tex.SetPixel(x, y, new Color(u, v, 0.5f + 0.5f * Mathf.Sin(u * Mathf.PI * 2f), 1f));
            }
        }
        tex.Apply();
        File.WriteAllBytes(texPath, tex.EncodeToPNG());
        UnityEngine.Object.DestroyImmediate(tex);
        AssetDatabase.ImportAsset(texPath, ImportAssetOptions.ForceUpdate);
        var importedTex = AssetDatabase.LoadAssetAtPath<Texture2D>(texPath);

        birpPrefabPath = CreateSaberPrefab(
            "BiRP",
            importedTex,
            "DemoSaber/BiRP/UnlitGlow",
            "DemoSaber/BiRP/LitFresnel",
            "DemoSaber/BiRP/Distortion"
        );
        urpPrefabPath = CreateSaberPrefab(
            "URP",
            importedTex,
            "DemoSaber/URP/UnlitGlow",
            "DemoSaber/URP/LitFresnel",
            "DemoSaber/URP/Distortion"
        );

        AssetDatabase.SaveAssets();
        AssetDatabase.Refresh();
    }

    static string CreateSaberPrefab(
        string prefix,
        Texture2D tex,
        string unlitShaderName,
        string litShaderName,
        string distortionShaderName)
    {
        var unlitMat = CreateMaterial($"{GeneratedDir}/{prefix}_UnlitGlow.mat", unlitShaderName, "_MainTex", tex);
        var litMat = CreateMaterial($"{GeneratedDir}/{prefix}_LitFresnel.mat", litShaderName, "_MainTex", tex);
        var distMat = CreateMaterial($"{GeneratedDir}/{prefix}_Distortion.mat", distortionShaderName, "_NormalMap", tex);

        var root = new GameObject("_customsaber");
        try
        {
            BuildSaberSide(root.transform, "LeftSaber", -0.25f, unlitMat, litMat, distMat);
            BuildSaberSide(root.transform, "RightSaber", 0.25f, unlitMat, litMat, distMat);

            var prefabPath = $"{GeneratedDir}/{prefix}Saber.prefab";
            var prefab = PrefabUtility.SaveAsPrefabAsset(root, prefabPath);
            if (prefab == null)
            {
                throw new InvalidOperationException($"Could not save prefab {prefabPath}");
            }
            return prefabPath;
        }
        finally
        {
            UnityEngine.Object.DestroyImmediate(root);
        }
    }

    static void BuildSaberSide(
        Transform parent,
        string sideName,
        float xOffset,
        Material unlitMat,
        Material litMat,
        Material distMat)
    {
        var side = new GameObject(sideName);
        side.transform.SetParent(parent, false);
        side.transform.localPosition = new Vector3(xOffset, 0f, 0f);

        AddPart(side.transform, "Blade", PrimitiveType.Cylinder, new Vector3(0f, 0f, 0.55f), new Vector3(0.03f, 0.5f, 0.03f), unlitMat);
        AddPart(side.transform, "Hilt", PrimitiveType.Capsule, new Vector3(0f, 0f, 0f), new Vector3(0.04f, 0.12f, 0.04f), litMat);
        AddPart(side.transform, "Aura", PrimitiveType.Cube, new Vector3(0f, 0f, 0.55f), new Vector3(0.06f, 0.06f, 0.9f), distMat);
    }

    static void AddPart(Transform parent, string name, PrimitiveType primitive, Vector3 pos, Vector3 scale, Material mat)
    {
        var go = GameObject.CreatePrimitive(primitive);
        go.name = name;
        go.transform.SetParent(parent, false);
        go.transform.localPosition = pos;
        go.transform.localScale = scale;
        var collider = go.GetComponent<Collider>();
        if (collider != null)
        {
            UnityEngine.Object.DestroyImmediate(collider);
        }
        var renderer = go.GetComponent<MeshRenderer>();
        renderer.sharedMaterial = mat;
    }

    static Material CreateMaterial(string path, string shaderName, string texProp, Texture2D tex)
    {
        var shader = Shader.Find(shaderName);
        if (shader == null)
        {
            throw new InvalidOperationException($"Shader not found: {shaderName}");
        }
        var mat = new Material(shader);
        mat.SetTexture(texProp, tex);
        AssetDatabase.CreateAsset(mat, path);
        return mat;
    }

    static void BuildPair(string outDir, BuildTarget target, string suffix, string birpPrefab, string urpPrefab)
    {
        if (target == BuildTarget.StandaloneWindows64)
        {
            PlayerSettings.SetUseDefaultGraphicsAPIs(target, false);
            PlayerSettings.SetGraphicsAPIs(target, new[] { GraphicsDeviceType.Direct3D11 });
        }
        else if (target == BuildTarget.Android)
        {
            PlayerSettings.SetUseDefaultGraphicsAPIs(target, false);
            PlayerSettings.SetGraphicsAPIs(target, new[] { GraphicsDeviceType.OpenGLES3 });
        }

        var staging = Path.Combine(outDir, $"staging-{suffix}");
        Directory.CreateDirectory(staging);

        var urpAsset = EnsureUrpAsset();

        var mode = ReadArg("-urpMode") ?? "both";
        if (mode == "both" || mode == "birp")
        {
            var birpBuilds = new[]
            {
                new AssetBundleBuild
                {
                    assetBundleName = $"birp-{suffix}.bundle",
                    assetNames = new[] { birpPrefab },
                },
            };
            GraphicsSettings.defaultRenderPipeline = null;
            SetAllQualityPipelines(null);
            BuildOne(staging, outDir, birpBuilds, target);
        }

        if (mode == "both" || mode == "urp")
        {
            var urpBuilds = new[]
            {
                new AssetBundleBuild
                {
                    assetBundleName = $"urp-{suffix}.bundle",
                    assetNames = new[] { urpPrefab },
                },
            };
            GraphicsSettings.defaultRenderPipeline = urpAsset;
            SetAllQualityPipelines(urpAsset);
            AssetDatabase.SaveAssets();
            if (GraphicsSettings.TryGetRenderPipelineSettings<URPShaderStrippingSetting>(out var stripping))
            {
                stripping.stripUnusedVariants = false;
                stripping.stripUnusedPostProcessingVariants = false;
                stripping.stripScreenCoordOverrideVariants = false;
                Debug.Log("[BuildDemoBundles] Disabled URP shader stripping");
            }
            else
            {
                Debug.LogWarning("[BuildDemoBundles] Could not get URPShaderStrippingSetting");
            }
            Debug.Log($"[BuildDemoBundles] defaultRP={GraphicsSettings.defaultRenderPipeline} currentRP={GraphicsSettings.currentRenderPipeline}");
            LogShaderMessages("DemoSaber/URP/UnlitGlow");
            LogShaderMessages("DemoSaber/URP/LitFresnel");
            LogShaderMessages("DemoSaber/URP/Distortion");
            BuildOne(staging, outDir, urpBuilds, target);
        }
    }

    static void SetAllQualityPipelines(RenderPipelineAsset asset)
    {
        var prev = QualitySettings.GetQualityLevel();
        for (var i = 0; i < QualitySettings.names.Length; i++)
        {
            QualitySettings.SetQualityLevel(i, false);
            QualitySettings.renderPipeline = asset;
        }
        QualitySettings.SetQualityLevel(prev, false);
    }

    static void LogShaderMessages(string name)
    {
        var shader = Shader.Find(name);
        if (shader == null) return;
        foreach (var msg in ShaderUtil.GetShaderMessages(shader))
        {
            Debug.Log($"[ShaderMsg] {name} ({msg.severity}): {msg.message} ({msg.file}:{msg.line})");
        }
    }

    static UniversalRenderPipelineAsset EnsureUrpAsset()
    {
        var assetPath = $"{GeneratedDir}/DemoURPAsset.asset";
        var existing = AssetDatabase.LoadAssetAtPath<UniversalRenderPipelineAsset>(assetPath);
        if (existing != null)
        {
            return existing;
        }
        var rendererData = ScriptableObject.CreateInstance<UniversalRendererData>();
        AssetDatabase.CreateAsset(rendererData, $"{GeneratedDir}/DemoURPRenderer.asset");
        var urpAsset = UniversalRenderPipelineAsset.Create(rendererData);
        urpAsset.supportsCameraOpaqueTexture = true;
        urpAsset.supportsCameraDepthTexture = true;
        AssetDatabase.CreateAsset(urpAsset, assetPath);
        AssetDatabase.SaveAssets();
        return urpAsset;
    }

    static void BuildOne(string staging, string outDir, AssetBundleBuild[] builds, BuildTarget target)
    {
        var manifest = BuildPipeline.BuildAssetBundles(
            staging,
            builds,
            BuildAssetBundleOptions.ChunkBasedCompression | BuildAssetBundleOptions.ForceRebuildAssetBundle,
            target
        );
        if (manifest == null)
        {
            throw new InvalidOperationException($"BuildAssetBundles failed for {target}");
        }

        foreach (var build in builds)
        {
            var src = Path.Combine(staging, build.assetBundleName);
            var dst = Path.Combine(outDir, build.assetBundleName);
            File.Copy(src, dst, true);
            Debug.Log($"[BuildDemoBundles] Wrote {dst} ({new FileInfo(dst).Length} bytes)");
        }
    }
}
