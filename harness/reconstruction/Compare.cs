using System;
using System.IO;
using UnityEditor;
using UnityEditor.Rendering;
using UnityEditor.SceneManagement;
using UnityEngine;
using Object = UnityEngine.Object;

// Runs in an isolated project. The original shader sources and the recovered
// shaders are all compiled by the same editor for the same device.
public static class Compare
{
    const int Size = 160;

    public static void Run()
    {
        EditorSceneManager.NewScene(NewSceneSetup.EmptyScene);
        var camera = new GameObject().AddComponent<Camera>();
        camera.clearFlags = CameraClearFlags.SolidColor;
        camera.backgroundColor = new Color(.19f, .12f, .32f, 1);
        camera.depthTextureMode = DepthTextureMode.Depth;
        camera.transform.position = new Vector3(0, 0, -3);
        camera.targetTexture = new RenderTexture(Size, Size, 24, RenderTextureFormat.ARGB32);
        var light = new GameObject().AddComponent<Light>();
        light.type = LightType.Directional;
        light.transform.rotation = Quaternion.Euler(20, -30, 0);

        var mesh = GameObject.CreatePrimitive(PrimitiveType.Sphere);
        mesh.transform.localScale = new Vector3(2.4f, 2f, 1.8f);
        var background = GameObject.CreatePrimitive(PrimitiveType.Quad);
        background.transform.position = new Vector3(0, 0, 1.5f);
        background.transform.localScale = Vector3.one * 6;
        var tex = new Texture2D(32, 32, TextureFormat.RGBA32, false);
        for (int y = 0; y < 32; y++)
            for (int x = 0; x < 32; x++)
                tex.SetPixel(x, y, new Color(x / 31f, y / 31f, (x / 4 + y / 4) % 2 * .8f + .1f, 1));
        tex.Apply();
        background.GetComponent<Renderer>().sharedMaterial =
            new Material(Shader.Find("Unlit/Texture")) { mainTexture = tex };

        Color32[] Draw(Shader shader, string label, int view)
        {
            if (!shader || !shader.isSupported) throw new Exception($"Unsupported {label}");
            var mat = new Material(shader);
            if (mat.HasProperty("_MainTex"))
            {
                mat.mainTexture = tex;
                mat.mainTextureScale = new Vector2(1.3f, 1.1f);
            }
            if (mat.HasProperty("_NormalMap")) mat.SetTexture("_NormalMap", tex);
            if (view != 0)
            {
                if (mat.HasProperty("_Strength")) mat.SetFloat("_Strength", .12f);
                if (mat.HasProperty("_Glow")) mat.SetFloat("_Glow", .33f);
                if (mat.HasProperty("_RimPower")) mat.SetFloat("_RimPower", 1.7f);
                if (mat.HasProperty("_Color")) mat.SetColor("_Color", new Color(.24f, .91f, .7f, 1));
            }
            mesh.GetComponent<Renderer>().sharedMaterial = mat;
            camera.Render();
            foreach (var message in ShaderUtil.GetShaderMessages(shader))
                if (message.severity == ShaderCompilerMessageSeverity.Error)
                    throw new Exception($"{label} line {message.line}: {message.message}");

            RenderTexture.active = camera.targetTexture;
            var image = new Texture2D(Size, Size, TextureFormat.RGBA32, false);
            image.ReadPixels(new Rect(0, 0, Size, Size), 0, 0);
            image.Apply();
            RenderTexture.active = null;
            File.WriteAllBytes($"{label}-{view}.png", image.EncodeToPNG());
            var pixels = image.GetPixels32();
            Object.DestroyImmediate(image);
            Object.DestroyImmediate(mat);
            return pixels;
        }

        int failed = 0;
        foreach (string api in new[] { "pc", "quest" })
        {
            for (int i = 0; i < 3; i++)
            {
                var recovered = AssetDatabase.LoadAssetAtPath<Shader>($"Assets/{api}{i}.shader");
                const string prefix = "BundleFairy/DemoSaber/BiRP/";
                if (!recovered || !recovered.name.StartsWith(prefix))
                    throw new Exception($"Missing demo shader {api}{i}");
                var name = recovered.name.Substring(prefix.Length);
                var original = AssetDatabase.LoadAssetAtPath<Shader>($"Assets/BiRP_{name}.shader");
                for (int view = 0; view < 2; view++)
                {
                    mesh.transform.position = new Vector3(view * .2f, 0, 0);
                    mesh.transform.rotation = Quaternion.Euler(15, view * 52, 20);
                    mesh.SetActive(false);
                    var empty = Draw(original, "background", view);
                    mesh.SetActive(true);
                    var reference = Draw(original, name, view);
                    var test = Draw(recovered, $"{api}-{name}", view);
                    int visible = 0, changed = 0, peak = 0;
                    for (int j = 0; j < test.Length; j++)
                    {
                        var a = reference[j];
                        var b = test[j];
                        if (!a.Equals(empty[j])) visible++;
                        int diff = Math.Max(Math.Max(Math.Abs(a.r - b.r), Math.Abs(a.g - b.g)),
                                            Math.Max(Math.Abs(a.b - b.b), Math.Abs(a.a - b.a)));
                        if (diff > 2) changed++;
                        peak = Math.Max(peak, diff);
                    }
                    Debug.Log($"COMPARE {api} {name} {view} visible={visible} over2={changed} max={peak}");
                    if (visible < 1000 || changed > 100) failed++;
                }
            }
        }
        EditorApplication.Exit(failed == 0 ? 0 : 1);
    }
}
