Shader "DemoSaber/BiRP/Distortion"
{
    Properties
    {
        _NormalMap ("Distortion Map", 2D) = "bump" {}
        _Strength ("Strength", Range(0, 0.2)) = 0.05
        _Tint ("Tint", Color) = (0.8, 0.95, 1, 1)
    }
    SubShader
    {
        Tags { "RenderType"="Transparent" "Queue"="Transparent" }

        GrabPass { "_GrabTexture" }

        Pass
        {
            Blend SrcAlpha OneMinusSrcAlpha
            ZWrite Off

            CGPROGRAM
            #pragma vertex vert
            #pragma fragment frag
            #pragma multi_compile_instancing
            #pragma multi_compile _ STEREO_INSTANCING_ON STEREO_MULTIVIEW_ON

            #include "UnityCG.cginc"

            struct appdata
            {
                float4 vertex : POSITION;
                float2 uv : TEXCOORD0;
                UNITY_VERTEX_INPUT_INSTANCE_ID
            };

            struct v2f
            {
                float4 vertex : SV_POSITION;
                float2 uv : TEXCOORD0;
                float4 grabPos : TEXCOORD1;
                UNITY_VERTEX_OUTPUT_STEREO
            };

            sampler2D _NormalMap;
            float4 _NormalMap_ST;
            float _Strength;
            fixed4 _Tint;
            UNITY_DECLARE_SCREENSPACE_TEXTURE(_GrabTexture);
            UNITY_DECLARE_DEPTH_TEXTURE(_CameraDepthTexture);

            v2f vert(appdata v)
            {
                v2f o;
                UNITY_SETUP_INSTANCE_ID(v);
                UNITY_INITIALIZE_VERTEX_OUTPUT_STEREO(o);
                o.vertex = UnityObjectToClipPos(v.vertex);
                o.uv = TRANSFORM_TEX(v.uv, _NormalMap);
                o.grabPos = ComputeGrabScreenPos(o.vertex);
                return o;
            }

            fixed4 frag(v2f i) : SV_Target
            {
                UNITY_SETUP_STEREO_EYE_INDEX_POST_VERTEX(i);
                float2 offset = (tex2D(_NormalMap, i.uv).rg * 2.0 - 1.0) * _Strength;
                float2 screenUV = i.grabPos.xy / i.grabPos.w + offset;
                fixed4 bg = UNITY_SAMPLE_SCREENSPACE_TEXTURE(_GrabTexture, screenUV);
                float depth = SAMPLE_DEPTH_TEXTURE(_CameraDepthTexture, screenUV);
                return fixed4(bg.rgb * _Tint.rgb + depth * 0.05, _Tint.a);
            }
            ENDCG
        }
    }
}
