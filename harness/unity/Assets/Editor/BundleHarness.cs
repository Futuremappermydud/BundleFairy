using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using UnityEditor;
using UnityEngine;
using Object = UnityEngine.Object;

/// Loads asset bundles in batch mode and records what Unity made of them.
///
/// Unity -batchmode -projectPath harness/unity -executeMethod BundleHarness.Run
///       -harnessInput <directory, or text file with one bundle path per line>
///       -harnessOutput <file>
///
/// The output is JSON Lines: the environment, then for each bundle a "begin" line
/// and a "result" line. A "begin" with no "result" means the editor died on it.
public static class BundleHarness
{
    // Longer arrays are hashed by size only. Meshes and textures have their own hashes.
    const int MaxHashedArray = 4096;

    [Serializable]
    class Line
    {
        public string kind;
        public string path;
    }

    [Serializable]
    class EnvironmentLine : Line
    {
        public string editor = Application.unityVersion;
        public string graphicsApi = SystemInfo.graphicsDeviceType.ToString();
        public string graphicsDevice = SystemInfo.graphicsDeviceName;
    }

    [Serializable]
    class Result : Line
    {
        public bool loaded;
        public string bundleName = "";
        /// An exception thrown while loading or examining the bundle.
        public string exception = "";
        public List<string> assetPaths = new();
        public List<ObjectInfo> assets = new();
        /// The object chosen as the saber, and whether it could be instantiated.
        public string prefab = "";
        public bool instantiated;
        public Hierarchy hierarchy = new();
        public List<MeshInfo> meshes = new();
        public List<MaterialInfo> materials = new();
        public List<ShaderInfo> shaders = new();
        public List<TextureInfo> textures = new();
        /// Everything the assets refer to, including the kinds listed above.
        public List<ObjectInfo> objects = new();
        public List<string> errors = new();
        public List<string> warnings = new();
    }

    [Serializable]
    class Hierarchy
    {
        public int gameObjects;
        public int components;
        public int missingScripts;
        public List<Count> componentTypes = new();
    }

    [Serializable]
    class Count
    {
        public string type;
        public int count;
    }

    [Serializable]
    class ObjectInfo
    {
        public string type;
        public string name;
        public string hash;
    }

    [Serializable]
    class MeshInfo
    {
        public string name;
        public int vertices;
        public int subMeshes;
        public long indices;
        public string hash;
    }

    [Serializable]
    class MaterialInfo
    {
        public string name;
        public string shader;
        public bool shaderSupported;
    }

    [Serializable]
    class ShaderInfo
    {
        public string name;
        /// Also true when only a fallback shader works here, so it proves little.
        public bool isSupported;
    }

    [Serializable]
    class TextureInfo
    {
        public string name;
        public string type;
        public int width;
        public int height;
        public int mipmaps;
        public string format;
        /// Hash of every mip as the GPU draws it, so it depends on the machine.
        public string pixelHash;
    }

    public static void Run()
    {
        try
        {
            var input = Argument("-harnessInput");
            var output = Argument("-harnessOutput");
            var paths = Directory.Exists(input)
                ? Directory.GetFiles(input).OrderBy(path => path, StringComparer.Ordinal).ToArray()
                : File.ReadAllLines(input).Where(line => line.Length > 0).ToArray();
            File.WriteAllText(output, "");
            Append(output, new EnvironmentLine { kind = "environment" });
            foreach (var path in paths)
            {
                Append(output, new Line { kind = "begin", path = path });
                Append(output, Examine(path));
            }
            EditorApplication.Exit(0);
        }
        catch (Exception exception)
        {
            Debug.LogException(exception);
            EditorApplication.Exit(1);
        }
    }

    static string Argument(string name)
    {
        var args = Environment.GetCommandLineArgs();
        var index = Array.IndexOf(args, name);
        if (index < 0 || index + 1 >= args.Length) throw new ArgumentException("missing " + name);
        return args[index + 1];
    }

    static void Append(string output, Line line) =>
        File.AppendAllText(output, JsonUtility.ToJson(line) + "\n");

    static Result Examine(string path)
    {
        var result = new Result { kind = "result", path = path };
        Application.LogCallback log = (message, _, type) =>
        {
            var list = type == LogType.Warning ? result.warnings : result.errors;
            if (type != LogType.Log) list.Add(message.Replace(path, "<bundle>").Trim());
        };
        AssetBundle bundle = null;
        GameObject instance = null;
        Application.logMessageReceived += log;
        try
        {
            bundle = AssetBundle.LoadFromFile(path);
            result.loaded = bundle != null;
            if (result.loaded) Describe(bundle, result, out instance);
        }
        catch (Exception exception)
        {
            result.exception = exception.ToString().Replace(path, "<bundle>");
        }
        finally
        {
            if (instance != null) Object.DestroyImmediate(instance);
            if (bundle != null) bundle.Unload(true);
            // Covers a bundle that half loaded and gave us no handle.
            AssetBundle.UnloadAllAssetBundles(true);
            EditorUtility.UnloadUnusedAssetsImmediate();
            Application.logMessageReceived -= log;
        }
        return result;
    }

    static void Describe(AssetBundle bundle, Result result, out GameObject instance)
    {
        instance = null;
        result.bundleName = bundle.name;
        result.assetPaths = bundle.GetAllAssetNames().OrderBy(name => name, StringComparer.Ordinal).ToList();
        var assets = bundle.LoadAllAssets();
        result.assets = Infos(assets);

        var prefab = FindSaber(assets);
        if (prefab != null)
        {
            result.prefab = prefab.name;
            instance = Object.Instantiate(prefab);
            result.instantiated = instance != null;
            if (result.instantiated) result.hierarchy = Examine(instance);
        }

        var objects = EditorUtility.CollectDependencies(assets).Where(item => item != null).ToArray();
        result.objects = Infos(objects);
        result.meshes = Sorted(objects.OfType<Mesh>().Select(Info));
        result.materials = Sorted(objects.OfType<Material>().Select(Info));
        result.shaders = Sorted(objects.OfType<Shader>().Select(Info));
        result.textures = Sorted(objects.OfType<Texture>().Select(Info));
    }

    /// `.saber` bundles name their prefab `_CustomSaber`, and `.whacker` ones `_Whacker`.
    static GameObject FindSaber(Object[] assets)
    {
        var prefabs = assets.OfType<GameObject>().ToArray();
        return prefabs.FirstOrDefault(item => item.name is "_CustomSaber" or "_Whacker")
            ?? prefabs.FirstOrDefault();
    }

    static Hierarchy Examine(GameObject root)
    {
        var objects = root.GetComponentsInChildren<Transform>(true).Select(item => item.gameObject).ToArray();
        var components = objects.SelectMany(item => item.GetComponents<Component>()).ToArray();
        return new Hierarchy
        {
            gameObjects = objects.Length,
            components = components.Length,
            missingScripts = objects.Sum(GameObjectUtility.GetMonoBehavioursWithMissingScriptCount),
            componentTypes = components
                .GroupBy(item => item == null ? "(missing script)" : item.GetType().Name)
                .OrderBy(group => group.Key, StringComparer.Ordinal)
                .Select(group => new Count { type = group.Key, count = group.Count() })
                .ToList(),
        };
    }

    static List<ObjectInfo> Infos(IEnumerable<Object> objects) =>
        Sorted(objects.Where(item => item != null).Select(item => new ObjectInfo
        {
            type = item.GetType().Name,
            name = item.name,
            hash = HashProperties(item),
        }));

    static MeshInfo Info(Mesh mesh)
    {
        var info = new MeshInfo { name = mesh.name, vertices = mesh.vertexCount, subMeshes = mesh.subMeshCount };
        for (var i = 0; i < mesh.subMeshCount; i++) info.indices += mesh.GetIndexCount(i);
        // Meshes that are not readable have only a GPU copy. MeshUtility returns null
        // pointers for them, which crash the editor when read.
        var hash = new Hash128();
        for (var stream = 0; stream < mesh.vertexBufferCount; stream++)
        {
            using var vertices = mesh.GetVertexBuffer(stream);
            Append(ref hash, vertices);
        }
        // Unity throws rather than return null for a mesh with no triangles.
        if (info.indices > 0)
        {
            using var indices = mesh.GetIndexBuffer();
            Append(ref hash, indices);
        }
        info.hash = hash.ToString();
        return info;
    }

    static void Append(ref Hash128 hash, GraphicsBuffer buffer)
    {
        if (buffer == null) return;
        var data = new byte[buffer.count * buffer.stride];
        buffer.GetData(data);
        hash.Append(data);
    }

    static MaterialInfo Info(Material material) => new()
    {
        name = material.name,
        shader = material.shader == null ? "" : material.shader.name,
        shaderSupported = material.shader != null && material.shader.isSupported,
    };

    static ShaderInfo Info(Shader shader) => new()
    {
        name = shader.name,
        isSupported = shader.isSupported,
    };

    static TextureInfo Info(Texture texture) => new()
    {
        name = texture.name,
        type = texture.GetType().Name,
        width = texture.width,
        height = texture.height,
        mipmaps = texture.mipmapCount,
        format = texture is Texture2D flat ? flat.format.ToString() : texture.graphicsFormat.ToString(),
        pixelHash = texture is Texture2D ? HashPixels(texture) : "",
    };

    /// Most textures are not readable, so draw each mip at its own size and read that.
    static string HashPixels(Texture texture)
    {
        var hash = new Hash128();
        for (var mip = 0; mip < texture.mipmapCount; mip++)
        {
            var width = Math.Max(1, texture.width >> mip);
            var height = Math.Max(1, texture.height >> mip);
            var target = RenderTexture.GetTemporary(
                width, height, 0, RenderTextureFormat.ARGB32, RenderTextureReadWrite.Linear);
            var copy = new Texture2D(width, height, TextureFormat.RGBA32, false, true);
            var previous = RenderTexture.active;
            try
            {
                Graphics.Blit(texture, target);
                RenderTexture.active = target;
                copy.ReadPixels(new Rect(0, 0, width, height), 0, 0);
                hash.Append(copy.GetRawTextureData<byte>());
            }
            finally
            {
                RenderTexture.active = previous;
                RenderTexture.ReleaseTemporary(target);
                Object.DestroyImmediate(copy);
            }
        }
        return hash.ToString();
    }

    /// Hashes every serialized value. References count by type and name, because
    /// object ids change from run to run.
    static string HashProperties(Object item)
    {
        var text = new StringBuilder();
        using var serialized = new SerializedObject(item);
        var property = serialized.GetIterator();
        var enter = true;
        while (property.Next(enter))
        {
            enter = true;
            // Neither comes from the bundle. The first is obsolete and holds random memory;
            // the second is filled in when the editor compiles its own shaders.
            if (property.propertyPath is "m_NavMeshLayer" or "m_CompileInfo")
            {
                enter = false;
                continue;
            }
            text.Append(property.propertyPath).Append('=');
            switch (property.propertyType)
            {
                case SerializedPropertyType.Integer:
                case SerializedPropertyType.LayerMask:
                case SerializedPropertyType.Character:
                case SerializedPropertyType.ArraySize:
                case SerializedPropertyType.Enum:
                    text.Append(property.longValue);
                    break;
                case SerializedPropertyType.Boolean:
                    text.Append(property.boolValue);
                    break;
                case SerializedPropertyType.Float:
                    text.Append(BitConverter.DoubleToInt64Bits(property.doubleValue));
                    break;
                case SerializedPropertyType.String:
                    text.Append(property.stringValue);
                    enter = false;
                    break;
                case SerializedPropertyType.ObjectReference:
                    var target = property.objectReferenceValue;
                    text.Append(target == null ? "null" : target.GetType().Name + ":" + target.name);
                    enter = false;
                    break;
                default:
                    if (property.isArray && property.arraySize > MaxHashedArray)
                    {
                        text.Append(property.arraySize);
                        enter = false;
                    }
                    break;
            }
            text.Append('\n');
        }
        return Hash128.Compute(text.ToString()).ToString();
    }

    static List<T> Sorted<T>(IEnumerable<T> items) =>
        items.OrderBy(item => JsonUtility.ToJson(item), StringComparer.Ordinal).ToList();
}
