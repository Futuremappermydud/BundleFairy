// Draws jobs written by `cargo xtask render` with D3D11 and compares the eyes.
// It knows nothing about Unity: the job holds every byte the shaders read.
//
//   StereoRender.exe <jobs.jsonl> <results.jsonl>
using System.Runtime.InteropServices;
using System.Text.Json;
using Vortice.Direct3D;
using Vortice.Direct3D11;
using Vortice.DXGI;
using Vortice.Mathematics;

const int Size = 128;
var options = new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower, IncludeFields = true };
// Whoever started this watches the file for progress.
using var output = new StreamWriter(args[1]) { AutoFlush = true };
var renderer = new Renderer(Size);
Console.WriteLine($"device: {renderer.Description}");
foreach (var line in File.ReadLines(args[0]))
{
    var job = JsonSerializer.Deserialize<Job>(line, options)!;
    var result = new Result { name = job.name };
    // What Game Porting Toolkit prints after this is about this job.
    Console.WriteLine($"job: {job.name}");
    try { renderer.Run(job, result); }
    catch (Exception error) { result.error = error.Message; }
    output.WriteLine(JsonSerializer.Serialize(result, options));
}

class Job
{
    public string name = "";
    /// The original: one draw for each eye, or an instanced one for both.
    public Draw[] eyes = [];
    public Draw? both;
    /// What to compare with it: an instanced draw, or one for each eye.
    public Draw? stereo;
    public Draw[] separate = [];
    /// Draw as Unity does into a texture: depth is reversed, so 1 is near, and
    /// the image is upside down, which also swaps front and back faces.
    public bool reversed;
    /// Filter textures. Comparisons are never filtered.
    public bool linear;
    /// Where to save both eyes' RGBA floats, top row first.
    public string? pixels;
}

class Draw
{
    public int instances;
    /// How many vertices the first stage after the vertex shader takes in, if
    /// there is no hull shader: 1 for points, 3 for triangles.
    public int points = 3;
    /// Vertex, hull, domain, geometry and pixel. Those in between may be missing.
    public Stage?[] stages = [];
    public Input[] inputs = [];
}

class Stage
{
    public string code = "";
    public Buffer[] buffers = [];
    public Texture[] textures = [];
    /// 1 compares with less-or-equal, 2 with greater-or-equal, 0 not at all.
    public int[] samplers = [];
}

class Input { public string name = ""; public int index; public int attribute; }
class Buffer { public int slot; public string data = ""; }
class Texture
{
    public int slot;
    /// 2d, 2darray, 3d, cube or structured.
    public string kind = "";
    public int width, height, depth, stride;
    /// Keep only the first channel. Direct3D defines comparisons for that alone.
    public bool single;
    /// RGBA floats, or raw bytes if structured.
    public string data = "";
}

class Result
{
    public string name = "";
    public string? error;
    /// Pixels drawn in each eye of the original.
    public int[] covered = [0, 0];
    /// Pixels that differ from the original, and by how much at most.
    public int[] different = [0, 0];
    public float[] largest = [0, 0];
    /// Pixels that differ between the original's two eyes.
    public int between_eyes;
    /// How many draws were lost at first, and came out when drawn again.
    public int redrawn;
}

class Renderer
{
    const float Tolerance = 1e-3f;
    readonly int size;
    readonly ID3D11Device device;
    readonly ID3D11DeviceContext context;
    readonly ID3D11Buffer vertices, indices;
    readonly int indexCount;
    readonly ID3D11SamplerState sampler, smooth, comparison, reversedComparison;
    readonly ID3D11DepthStencilState forward, reversed;
    readonly ID3D11RasterizerState normal, flipped;
    Job job = new();
    readonly ID3D11Texture2D color, depth, staging;
    readonly ID3D11RenderTargetView[] colorViews;
    readonly ID3D11DepthStencilView[] depthViews;
    const int Attributes = 12, VertexStride = Attributes * 16;
    public readonly string Description;

    public Renderer(int size)
    {
        this.size = size;
        D3D11.D3D11CreateDevice(null, DriverType.Hardware, DeviceCreationFlags.None,
            [FeatureLevel.Level_11_0], out device!, out context!).CheckError();
        var options = device.CheckFeatureSupport<FeatureDataD3D11Options3>(Vortice.Direct3D11.Feature.D3D11Options3);
        using var dxgi = device.QueryInterface<IDXGIDevice>();
        Description = $"{dxgi.GetAdapter().Description.Description}, slices from any stage: {options.VPAndRTArrayIndexFromAnyShaderFeedingRasterizer}";

        (vertices, indices, indexCount) = Mesh();
        SamplerDescription Sampler(Filter filter, ComparisonFunction function) => new(filter,
            TextureAddressMode.Clamp, TextureAddressMode.Clamp, TextureAddressMode.Clamp, 0, 1, function, 0, float.MaxValue);
        sampler = device.CreateSamplerState(Sampler(Filter.MinMagMipPoint, ComparisonFunction.Never));
        smooth = device.CreateSamplerState(Sampler(Filter.MinMagMipLinear, ComparisonFunction.Never));
        comparison = device.CreateSamplerState(Sampler(Filter.ComparisonMinMagMipPoint, ComparisonFunction.LessEqual));
        reversedComparison = device.CreateSamplerState(Sampler(Filter.ComparisonMinMagMipPoint, ComparisonFunction.GreaterEqual));
        color = Target(Format.R32G32B32A32_Float, BindFlags.RenderTarget, ResourceUsage.Default);
        depth = Target(Format.D32_Float, BindFlags.DepthStencil, ResourceUsage.Default);
        staging = Target(Format.R32G32B32A32_Float, BindFlags.None, ResourceUsage.Staging);
        colorViews = Views((first, count) => device.CreateRenderTargetView(color,
            new RenderTargetViewDescription(color, RenderTargetViewDimension.Texture2DArray, Format.Unknown, 0, first, count)));
        depthViews = Views((first, count) => device.CreateDepthStencilView(depth,
            new DepthStencilViewDescription(depth, DepthStencilViewDimension.Texture2DArray, Format.Unknown, 0, first, count)));
        normal = device.CreateRasterizerState(new RasterizerDescription(CullMode.None, FillMode.Solid));
        flipped = device.CreateRasterizerState(new RasterizerDescription(CullMode.None, FillMode.Solid) { FrontCounterClockwise = true });
        ID3D11DepthStencilState Depth(ComparisonFunction function) => device.CreateDepthStencilState(
            new DepthStencilDescription(true, DepthWriteMask.All, function));
        forward = Depth(ComparisonFunction.LessEqual);
        reversed = Depth(ComparisonFunction.GreaterEqual);
        context.RSSetViewport(0, 0, size, size);
    }

    // Each eye alone, then both.
    static T[] Views<T>(Func<uint, uint, T> make) => [make(0, 1), make(1, 1), make(0, 2)];

    ID3D11Texture2D Target(Format format, BindFlags bind, ResourceUsage usage) => device.CreateTexture2D(
        new Texture2DDescription(format, (uint)size, (uint)size, 2, 1, bind, usage,
            usage == ResourceUsage.Staging ? CpuAccessFlags.Read : CpuAccessFlags.None));

    /// A bumpy sphere. Attribute 0 is position, 1 normal, 2 tangent, 3 colour,
    /// and the rest are texture coordinates.
    (ID3D11Buffer, ID3D11Buffer, int) Mesh()
    {
        const int N = 32;
        var data = new List<float>();
        for (int y = 0; y <= N; y++)
            for (int x = 0; x <= N; x++)
            {
                float u = x / (float)N, v = y / (float)N;
                float a = u * MathF.Tau, b = v * MathF.PI, r = 1 + 0.1f * MathF.Sin(5 * a) * MathF.Sin(3 * b);
                float nx = MathF.Sin(b) * MathF.Cos(a), ny = MathF.Cos(b), nz = MathF.Sin(b) * MathF.Sin(a);
                data.AddRange([nx * r, ny * r, nz * r, 1, nx, ny, nz, 0, -MathF.Sin(a), 0, MathF.Cos(a), 1]);
                data.AddRange([0.5f + 0.5f * u, 0.5f + 0.5f * v, 1 - 0.5f * u, 1]);
                for (int t = 4; t < Attributes; t++) data.AddRange([u, v, 0.5f, 0.5f]);
            }
        var order = new List<uint>();
        for (uint y = 0; y < N; y++)
            for (uint x = 0; x < N; x++)
            {
                uint i = y * (N + 1) + x, j = i + N + 1;
                order.AddRange([i, i + 1, j, j, i + 1, j + 1]);
            }
        return (device.CreateBuffer(data.ToArray(), BindFlags.VertexBuffer),
            device.CreateBuffer(order.ToArray(), BindFlags.IndexBuffer), order.Count);
    }

    public void Run(Job job, Result result)
    {
        this.job = job;
        const float Clear = -1234;
        // Game Porting Toolkit has lost a draw now and then, which leaves an eye
        // empty. A shader that draws nothing does so again.
        float[][] Drawn(Draw draw, int view)
        {
            int Empty(float[][] images) =>
                Enumerable.Range(0, 2).Count(eye => (view == 2 || view == eye) && images[eye].All(value => value == Clear));
            var images = Render(draw, view);
            int empty = Empty(images);
            if (empty == 0) return images;
            var again = Render(draw, view);
            if (Empty(again) >= empty) return images;
            result.redrawn++;
            return again;
        }
        float[][] Images(Draw? both, Draw[] eyes) => both != null ? Drawn(both, 2)
            : [Drawn(eyes[0], 0)[0], Drawn(eyes[1], 1)[1]];
        var expected = Images(job.both, job.eyes);
        Console.WriteLine("compared with:");
        var actual = job.stereo == null && job.separate.Length == 0 ? expected
            : Images(job.stereo, job.separate);
        if (job.pixels != null)
        {
            using var file = File.Create(job.pixels);
            foreach (var eye in actual) file.Write(MemoryMarshal.AsBytes<float>(eye));
        }
        for (int p = 0; p < size * size; p++)
        {
            bool eyesDiffer = false;
            for (int eye = 0; eye < 2; eye++)
            {
                bool covered = false;
                float worst = 0;
                for (int c = 0; c < 4; c++)
                {
                    float a = expected[eye][p * 4 + c], b = actual[eye][p * 4 + c];
                    covered |= a != Clear;
                    worst = MathF.Max(worst, Difference(a, b));
                    eyesDiffer |= Difference(expected[0][p * 4 + c], expected[1][p * 4 + c]) > Tolerance;
                }
                if (covered) result.covered[eye]++;
                if (worst > Tolerance) result.different[eye]++;
                result.largest[eye] = MathF.Max(result.largest[eye], MathF.Min(worst, 1e30f));
            }
            if (eyesDiffer) result.between_eyes++;
        }
    }

    static float Difference(float a, float b)
    {
        if (a.Equals(b)) return 0;
        if (!float.IsFinite(a) || !float.IsFinite(b)) return float.MaxValue;
        return MathF.Abs(a - b) / MathF.Max(1, MathF.Max(MathF.Abs(a), MathF.Abs(b)));
    }

    float[][] Render(Draw draw, int view)
    {
        var owned = new List<IDisposable>();
        T Own<T>(T item) where T : IDisposable { owned.Add(item); return item; }
        try
        {
            context.ClearRenderTargetView(colorViews[2], new Color4(-1234, -1234, -1234, -1234));
            context.ClearDepthStencilView(depthViews[2], DepthStencilClearFlags.Depth, job.reversed ? 0 : 1, 0);
            context.RSSetState(job.reversed ? flipped : normal);
            context.OMSetDepthStencilState(job.reversed ? reversed : forward);
            context.OMSetRenderTargets(colorViews[view], depthViews[view]);
            byte[] Code(int stage) => Convert.FromBase64String(draw.stages[stage]!.code);

            var elements = draw.inputs.Select(input => new InputElementDescription(input.name, (uint)input.index,
                Format.R32G32B32A32_Float, (uint)input.attribute * 16, 0)).ToArray();
            context.IASetInputLayout(elements.Length == 0 ? null : Own(device.CreateInputLayout(elements, Code(0))));
            context.IASetVertexBuffer(0, vertices, VertexStride);
            context.IASetIndexBuffer(indices, Format.R32_UInt, 0);
            bool patches = draw.stages[1] != null;
            context.IASetPrimitiveTopology(patches ? PrimitiveTopology.PatchListWith3ControlPoints
                : draw.points == 1 ? PrimitiveTopology.PointList : PrimitiveTopology.TriangleList);
            context.VSSetShader(Own(device.CreateVertexShader(Code(0))));
            context.HSSetShader(patches ? Own(device.CreateHullShader(Code(1))) : null);
            context.DSSetShader(patches ? Own(device.CreateDomainShader(Code(2))) : null);
            context.GSSetShader(draw.stages[3] != null ? Own(device.CreateGeometryShader(Code(3))) : null);
            context.PSSetShader(Own(device.CreatePixelShader(Code(4))));
            for (int stage = 0; stage < 5; stage++)
            {
                if (draw.stages[stage] is not { } inputs) continue;
                foreach (var buffer in inputs.buffers)
                {
                    var data = Convert.FromBase64String(buffer.data);
                    var made = Own(device.CreateBuffer(data, BindFlags.ConstantBuffer));
                    var slot = (uint)buffer.slot;
                    if (stage == 0) context.VSSetConstantBuffer(slot, made);
                    if (stage == 1) context.HSSetConstantBuffer(slot, made);
                    if (stage == 2) context.DSSetConstantBuffer(slot, made);
                    if (stage == 3) context.GSSetConstantBuffer(slot, made);
                    if (stage == 4) context.PSSetConstantBuffer(slot, made);
                }
                foreach (var texture in inputs.textures)
                {
                    var made = Own(Texture(texture, owned));
                    var slot = (uint)texture.slot;
                    if (stage == 0) context.VSSetShaderResource(slot, made);
                    if (stage == 1) context.HSSetShaderResource(slot, made);
                    if (stage == 2) context.DSSetShaderResource(slot, made);
                    if (stage == 3) context.GSSetShaderResource(slot, made);
                    if (stage == 4) context.PSSetShaderResource(slot, made);
                }
                for (int slot = 0; slot < inputs.samplers.Length; slot++)
                {
                    var state = inputs.samplers[slot] == 2 ? reversedComparison : inputs.samplers[slot] == 1 ? comparison : job.linear ? smooth : sampler;
                    if (stage == 0) context.VSSetSampler((uint)slot, state);
                    if (stage == 1) context.HSSetSampler((uint)slot, state);
                    if (stage == 2) context.DSSetSampler((uint)slot, state);
                    if (stage == 3) context.GSSetSampler((uint)slot, state);
                    if (stage == 4) context.PSSetSampler((uint)slot, state);
                }
            }
            context.DrawIndexedInstanced((uint)indexCount, (uint)draw.instances, 0, 0, 0);
            return Read();
        }
        finally
        {
            context.VSSetShader(null);
            context.GSSetShader(null);
            foreach (var item in owned) item.Dispose();
        }
    }

    ID3D11ShaderResourceView Texture(Texture texture, List<IDisposable> owned)
    {
        var data = Convert.FromBase64String(texture.data);
        uint width = (uint)texture.width, height = (uint)texture.height, depth = (uint)texture.depth;
        var format = Format.R32G32B32A32_Float;
        uint row = width * 16;
        if (texture.single)
        {
            format = Format.R32_Float;
            row = width * 4;
            data = data.Where((_, index) => index % 16 < 4).ToArray();
        }
        uint slice = row * height;
        var pin = GCHandle.Alloc(data, GCHandleType.Pinned);
        try
        {
            SubresourceData At(uint index) => new(pin.AddrOfPinnedObject() + (nint)(index * slice), row, slice);
            ID3D11Resource made;
            ShaderResourceViewDescription? view = null;
            if (texture.kind == "structured")
            {
                made = device.CreateBuffer(new BufferDescription((uint)data.Length, BindFlags.ShaderResource,
                    ResourceUsage.Default, CpuAccessFlags.None, ResourceOptionFlags.BufferStructured, (uint)texture.stride), At(0));
            }
            else if (texture.kind == "3d")
            {
                made = device.CreateTexture3D(new Texture3DDescription(format, width, height, depth, 1, BindFlags.ShaderResource), [At(0)]);
            }
            else
            {
                var flags = texture.kind == "cube" ? ResourceOptionFlags.TextureCube : ResourceOptionFlags.None;
                var image = device.CreateTexture2D(new Texture2DDescription(format, width, height, depth, 1,
                    BindFlags.ShaderResource, miscFlags: flags), Enumerable.Range(0, (int)depth).Select(i => At((uint)i)).ToArray());
                if (texture.kind == "2darray")
                    view = new ShaderResourceViewDescription(image, ShaderResourceViewDimension.Texture2DArray);
                made = image;
            }
            owned.Add(made);
            return device.CreateShaderResourceView(made, view);
        }
        finally { pin.Free(); }
    }

    float[][] Read()
    {
        context.CopyResource(staging, color);
        var eyes = new float[2][];
        for (uint eye = 0; eye < 2; eye++)
        {
            var mapped = context.Map(staging, eye, MapMode.Read);
            eyes[eye] = new float[size * size * 4];
            for (int y = 0; y < size; y++)
                Marshal.Copy(mapped.DataPointer + y * (int)mapped.RowPitch, eyes[eye], y * size * 4, size * 4);
            context.Unmap(staging, eye);
        }
        return eyes;
    }
}
