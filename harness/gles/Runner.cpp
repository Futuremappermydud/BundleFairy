// BundleFairy GLES runner. Each draw starts with `draw` and ends with `end`.
// program PATH, output PATH, size W H, multiview 0|1, instances N
// indices N INDEX..., attr NAME N X Y Z W..., clear R G B A
// depth off|lequal|gequal VALUE, uniform NAME float|int|uint COMPONENTS COUNT
// WORD... block NAME HEX, ssbo BINDING HEX texture NAME 2d|2darray|3d|cube
// FORMAT W H D point|linear repeat|clamp plain|compare HEX WORD is a
// hexadecimal 32-bit word. HEX is a contiguous string of raw bytes. Each output
// contains one or two tightly packed RGBA32F images, bottom row first. Failed
// draws log an error and leave an empty output where possible.
#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <dirent.h>
#include <dlfcn.h>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <limits>
#include <regex>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>
using E = void *;
using I = int;
using U = unsigned;
using F = float;
using B = unsigned char;
using S = const char *;
static void *el, *gl;
static E display;
static bool realMv = false, es31 = false;
// Apple's own OpenGL, which has geometry and tessellation stages but no
// multiview, storage buffers or OpenGL ES.
static bool desktop = false;
#define FN(ret, n, args)                                                       \
  using n##T = ret(*) args;                                                    \
  static n##T n
FN(E, eglGetDisplay, (E));
FN(E, eglGetProcAddress, (S));
FN(U, eglInitialize, (E, I *, I *));
FN(U, eglBindAPI, (U));
FN(U, eglChooseConfig, (E, const I *, E *, I, I *));
FN(E, eglCreateContext, (E, E, E, const I *));
FN(U, eglMakeCurrent, (E, E, E, E));
FN(S, glGetString, (U));
FN(void, glGetIntegerv, (U, I *));
FN(U, glGetError, ());
FN(U, glCreateShader, (U));
FN(void, glShaderSource, (U, I, const char *const *, const I *));
FN(void, glCompileShader, (U));
FN(void, glGetShaderiv, (U, U, I *));
FN(void, glGetShaderInfoLog, (U, I, I *, char *));
FN(U, glCreateProgram, ());
FN(void, glAttachShader, (U, U));
FN(void, glLinkProgram, (U));
FN(void, glGetProgramiv, (U, U, I *));
FN(void, glGetProgramInfoLog, (U, I, I *, char *));
FN(void, glDeleteShader, (U));
FN(void, glDeleteProgram, (U));
FN(void, glUseProgram, (U));
FN(void, glFrontFace, (U));
FN(I, glGetAttribLocation, (U, S));
FN(I, glGetUniformLocation, (U, S));
FN(U, glGetUniformBlockIndex, (U, S));
FN(void, glGetActiveUniform, (U, U, I, I *, I *, U *, char *));
FN(void, glGetActiveUniformBlockName, (U, U, I, I *, char *));
FN(void, glGetProgramInterfaceiv, (U, U, U, I *));
FN(void, glGetProgramResourceiv, (U, U, U, I, const U *, I, I *, I *));
FN(void, glGetActiveUniformBlockiv, (U, U, U, I *));
FN(void, glUniformBlockBinding, (U, U, U));
FN(void, glUniform1i, (I, I));
FN(void, glUniform1ui, (I, U));
FN(void, glUniform1fv, (I, I, const F *));
FN(void, glUniform2fv, (I, I, const F *));
FN(void, glUniform3fv, (I, I, const F *));
FN(void, glUniform4fv, (I, I, const F *));
FN(void, glUniform1iv, (I, I, const I *));
FN(void, glUniform2iv, (I, I, const I *));
FN(void, glUniform3iv, (I, I, const I *));
FN(void, glUniform4iv, (I, I, const I *));
FN(void, glUniform1uiv, (I, I, const U *));
FN(void, glUniform2uiv, (I, I, const U *));
FN(void, glUniform3uiv, (I, I, const U *));
FN(void, glUniform4uiv, (I, I, const U *));
FN(void, glGenBuffers, (I, U *));
FN(void, glBindBuffer, (U, U));
FN(void, glBufferData, (U, long, const void *, U));
FN(void, glBindBufferBase, (U, U, U));
FN(void, glGenVertexArrays, (I, U *));
FN(void, glBindVertexArray, (U));
FN(void, glEnableVertexAttribArray, (U));
FN(void, glVertexAttribPointer, (U, I, U, B, I, const void *));
FN(void, glDrawElementsInstanced, (U, I, U, const void *, I));
FN(void, glGenTextures, (I, U *));
FN(void, glBindTexture, (U, U));
FN(void, glTexParameteri, (U, U, I));
FN(void, glTexImage2D, (U, I, I, I, I, I, U, U, const void *));
FN(void, glTexImage3D, (U, I, I, I, I, I, I, U, U, const void *));
FN(void, glActiveTexture, (U));
FN(void, glGenFramebuffers, (I, U *));
FN(void, glBindFramebuffer, (U, U));
FN(void, glFramebufferTextureLayer, (U, U, U, I, I));
FN(U, glCheckFramebufferStatus, (U));
FN(void, glViewport, (I, I, I, I));
FN(void, glClearColor, (F, F, F, F));
FN(void, glClearDepthf, (F));
FN(void, glClear, (U));
FN(void, glEnable, (U));
FN(void, glDisable, (U));
FN(void, glDepthFunc, (U));
FN(void, glReadPixels, (I, I, I, I, U, U, void *));
FN(void, glDeleteBuffers, (I, const U *));
FN(void, glDeleteTextures, (I, const U *));
FN(void, glDeleteVertexArrays, (I, const U *));
FN(void, glDeleteFramebuffers, (I, const U *));
FN(void, glFramebufferTexture, (U, U, U, I));
FN(void, glPatchParameteri, (U, I));
static void *lookup(void *a, void *b, const char *n) {
  void *p = dlsym(a, n);
  return p ? p : dlsym(b, n);
}
static bool load(const std::string &dir, const std::string &backend) {
  bool direct = backend == "direct";
  desktop = backend == "opengl";
  std::string ep = dir +
                   (direct ? "/libswiftshader_libEGL.dylib" : "/libEGL.dylib"),
              gp = dir + (direct ? "/libswiftshader_libGLESv2.dylib"
                                 : "/libGLESv2.dylib");
  if (desktop)
    ep = gp = "/System/Library/Frameworks/OpenGL.framework/OpenGL";
  el = dlopen(ep.c_str(), RTLD_NOW | RTLD_LOCAL);
  gl = dlopen(gp.c_str(), RTLD_NOW | RTLD_LOCAL);
  if (!el || !gl) {
    const char *error = dlerror();
    std::cerr << "load failure " << ep << " / " << gp << ": "
              << (error ? error : "unknown error") << "\n";
    return false;
  }
#define L(x)                                                                   \
  x = (x##T)lookup(gl, el, #x);                                                \
  if (!x) {                                                                    \
    std::cerr << "missing " #x "\n";                                           \
    return false;                                                              \
  }
  if (desktop) {
    L(glFramebufferTexture);
    L(glPatchParameteri);
  } else {
    L(eglGetDisplay);
    L(eglGetProcAddress);
    L(eglInitialize);
    L(eglBindAPI);
    L(eglChooseConfig);
    L(eglCreateContext);
    L(eglMakeCurrent);
  }
  L(glGetString);
  L(glGetIntegerv);
  L(glGetError);
  L(glCreateShader);
  L(glShaderSource);
  L(glCompileShader);
  L(glGetShaderiv);
  L(glGetShaderInfoLog);
  L(glCreateProgram);
  L(glAttachShader);
  L(glLinkProgram);
  L(glGetProgramiv);
  L(glGetProgramInfoLog);
  L(glDeleteShader);
  L(glDeleteProgram);
  L(glUseProgram);
  L(glFrontFace);
  L(glGetAttribLocation);
  L(glGetUniformLocation);
  L(glGetUniformBlockIndex);
  L(glGetActiveUniform);
  L(glGetActiveUniformBlockName);
  L(glGetActiveUniformBlockiv);
  L(glUniformBlockBinding);
  L(glUniform1i);
  L(glUniform1ui);
  L(glUniform1fv);
  L(glUniform2fv);
  L(glUniform3fv);
  L(glUniform4fv);
  L(glUniform1iv);
  L(glUniform2iv);
  L(glUniform3iv);
  L(glUniform4iv);
  L(glUniform1uiv);
  L(glUniform2uiv);
  L(glUniform3uiv);
  L(glUniform4uiv);
  L(glGenBuffers);
  L(glBindBuffer);
  L(glBufferData);
  L(glBindBufferBase);
  L(glGenVertexArrays);
  L(glBindVertexArray);
  L(glEnableVertexAttribArray);
  L(glVertexAttribPointer);
  L(glDrawElementsInstanced);
  L(glGenTextures);
  L(glBindTexture);
  L(glTexParameteri);
  L(glTexImage2D);
  L(glTexImage3D);
  L(glActiveTexture);
  L(glGenFramebuffers);
  L(glBindFramebuffer);
  L(glFramebufferTextureLayer);
  L(glCheckFramebufferStatus);
  L(glViewport);
  L(glClearColor);
  L(glClearDepthf);
  L(glClear);
  L(glEnable);
  L(glDisable);
  L(glDepthFunc);
  L(glReadPixels);
  L(glDeleteBuffers);
  L(glDeleteTextures);
  L(glDeleteVertexArrays);
  L(glDeleteFramebuffers);
  return true;
}
static bool has(const char *s, const char *x) {
  if (!s)
    return false;
  std::istringstream words(s);
  std::string word;
  while (words >> word)
    if (word == x)
      return true;
  return false;
}
static bool context(E d) {
  I ma = 0, mi = 0;
  if (!eglInitialize(d, &ma, &mi)) {
    std::cerr << "eglInitialize failed\n";
    return false;
  }
  eglBindAPI(0x30A0);
  I ca[] = {0x3098, 3, 0x30FB, 1, 0x3038};
  E cfg = nullptr;
  I n = 0;
  I at[] = {0x3033, 1,      0x3040, 0x40,   0x3024, 8,     0x3023,
            8,      0x3022, 8,      0x3021, 8,      0x3038};
  if (!eglChooseConfig(d, at, &cfg, 1, &n) || !n)
    return false;
  E ctx = eglCreateContext(d, cfg, nullptr, ca);
  if (!ctx) {
    I cb[] = {0x3098, 3, 0x3038};
    ctx = eglCreateContext(d, cfg, nullptr, cb);
    es31 = false;
  }
  if (!ctx || !eglMakeCurrent(d, nullptr, nullptr, ctx))
    return false;
  I major = 0, minor = 0;
  glGetIntegerv(0x821B, &major);
  glGetIntegerv(0x821C, &minor);
  es31 = major > 3 || (major == 3 && minor >= 1);
  if (es31) {
    glGetProgramInterfaceiv =
        (glGetProgramInterfaceivT)eglGetProcAddress("glGetProgramInterfaceiv");
    glGetProgramResourceiv =
        (glGetProgramResourceivT)eglGetProcAddress("glGetProgramResourceiv");
    if (!glGetProgramInterfaceiv || !glGetProgramResourceiv)
      return false;
  }
  const char *ex = glGetString(0x1F03);
  auto req = (void (*)(S))eglGetProcAddress("glRequestExtensionANGLE");
  const char *requestable =
      has(ex, "GL_ANGLE_request_extension") ? glGetString(0x93A8) : nullptr;
  bool canRequestMv = has(requestable, "GL_OVR_multiview2");
  std::cout << "GL_REQUESTABLE_EXTENSIONS_ANGLE="
            << (requestable ? requestable : "(unavailable)") << "\n";
  if (req && canRequestMv && !has(ex, "GL_OVR_multiview2"))
    req("GL_OVR_multiview2");
  ex = glGetString(0x1F03);
  I views = 0;
  if (has(ex, "GL_OVR_multiview2"))
    glGetIntegerv(0x9631, &views);
  realMv = views >= 2 && eglGetProcAddress("glFramebufferTextureMultiviewOVR");
  std::cout << "GL_VERSION=" << glGetString(0x1F02)
            << "\nGL_RENDERER=" << glGetString(0x1F01) << "\nGL_OVR_multiview="
            << (has(ex, "GL_OVR_multiview") ? "yes" : "no")
            << " GL_OVR_multiview2="
            << (has(ex, "GL_OVR_multiview2") ? "yes" : "no")
            << " max_views=" << views << "\n";
  return true;
}
static bool desktopContext() {
  auto choose =
      (I(*)(const I *, E *, I *))lookup(gl, el, "CGLChoosePixelFormat");
  auto create = (I(*)(E, E, E *))lookup(gl, el, "CGLCreateContext");
  auto use = (I(*)(E))lookup(gl, el, "CGLSetCurrentContext");
  // kCGLPFAOpenGLProfile, kCGLOGLPVersion_GL4_Core.
  I attributes[] = {99, 0x4100, 0}, count = 0;
  E format = nullptr, made = nullptr;
  if (!choose || !create || !use || choose(attributes, &format, &count) ||
      !format || create(format, nullptr, &made) || use(made))
    return false;
  glEnable(0x884F); // Seamless cube maps, which OpenGL ES always has.
  std::cout << "GL_VERSION=" << glGetString(0x1F02)
            << "\nGL_RENDERER=" << glGetString(0x1F01) << "\n";
  return true;
}
static std::string read(const std::string &p) {
  std::ifstream f(p);
  std::stringstream s;
  s << f.rdbuf();
  return s.str();
}
static std::string extract(const std::string &source, const char *stage) {
  static const std::regex directive(
      R"re(^[ \t]*#[ \t]*(if|ifdef|ifndef|endif)\b(?:[ \t]+([A-Za-z_][A-Za-z_0-9]*))?)re");
  size_t begin = 0;
  int depth = 0;
  bool selected = false, comment = false;
  for (size_t pos = 0; pos < source.size();) {
    size_t end = source.find('\n', pos);
    if (end == source.npos)
      end = source.size();
    std::string line;
    for (size_t i = pos; i < end;) {
      if (source.compare(i, 2, "*/") == 0 && comment) {
        comment = false;
        i += 2;
      } else if (comment)
        ++i;
      else if (source.compare(i, 2, "//") == 0)
        break;
      else if (source.compare(i, 2, "/*") == 0) {
        comment = true;
        line += ' ';
        i += 2;
      } else
        line += source[i++];
    }
    std::smatch match;
    if (std::regex_search(line, match, directive)) {
      if (match[1] == "endif") {
        if (depth > 0 && !--depth && selected)
          return source.substr(begin, pos - begin);
      } else {
        if (!depth && match[1] == "ifdef" && match[2] == stage) {
          selected = true;
          begin = end + 1;
        }
        ++depth;
      }
    }
    pos = end + 1;
  }
  return {};
}
static std::string emu(std::string s) {
  static const std::regex extension(
      R"(^[ \t]*#[ \t]*extension[ \t]+GL_OVR_multiview2\b[^\r\n]*)",
      std::regex::multiline);
  static const std::regex layout(
      R"(layout\s*\(\s*num_views\s*=\s*2\s*\)\s*in\s*;)");
  static const std::regex view(R"(\bgl_ViewID_OVR\b)");
  s = std::regex_replace(s, extension, "");
  s = std::regex_replace(s, layout, "");
  if (!std::regex_search(s, view))
    return s;
  auto pos = s.find_first_not_of(" \t\r\n");
  auto newline = s.find('\n', pos);
  s = std::regex_replace(s, view, "bf_view_id");
  // Put the declaration before Unity's first use, after its extension
  // directives.
  auto declaration = s.find_first_not_of(" \t\r\n", newline + 1);
  while (declaration < s.size() && s[declaration] == '#') {
    auto end = s.find('\n', declaration);
    if (end == s.npos)
      break;
    if (s.compare(declaration, 3, "#if") == 0)
      break;
    declaration = s.find_first_not_of(" \t\r\n", end + 1);
  }
  if (declaration != s.npos)
    s.insert(declaration, "uniform highp uint bf_view_id;\n");
  return s;
}
static U shader(U ty, std::string s, const std::string &label, bool &ok) {
  U h = glCreateShader(ty);
  const char *p = s.c_str();
  glShaderSource(h, 1, &p, nullptr);
  glCompileShader(h);
  I x = 0;
  glGetShaderiv(h, 0x8B81, &x);
  if (!x) {
    I length = 0, n = 0;
    glGetShaderiv(h, 0x8B84, &length);
    std::string b(std::max(1, length), '\0');
    glGetShaderInfoLog(h, (I)b.size(), &n, b.data());
    std::cerr << label << " compile: " << b.substr(0, n) << "\n";
    ok = false;
  }
  return h;
}
static bool hasStage(const std::string &src, const char *stage) {
  return !extract(src, stage).empty();
}
// Writes a stage for desktop OpenGL 4.1, which has all of the language that
// Unity's programs use, but no extensions and no bindings in the text.
static std::string forDesktop(std::string s) {
  static const std::regex version(
      R"(^[ \t]*#[ \t]*version[ \t]+3[0-2]0[ \t]+es\b)", std::regex::multiline);
  static const std::regex extension(R"(^[ \t]*#[ \t]*extension\b[^\r\n]*)",
                                    std::regex::multiline);
  s = std::regex_replace(s, version, "#version 410 core");
  return std::regex_replace(s, extension, "");
}
// Apple's driver ignores gl_Layer when a geometry stage follows tessellation.
// So pass the layer on instead, and draw only what is for the wanted one.
static bool filtersLayers(const std::string &src) {
  return desktop && hasStage(src, "GEOMETRY") && hasStage(src, "HULL");
}
static void filterLayers(std::string &geometry, std::string &fragment) {
  static const std::regex layer(R"(\bgl_Layer\b)"), start(R"(#version[^\n]*\n)"),
      body(R"(\bvoid\s+main\s*\(\s*(void)?\s*\)\s*\{)");
  // One that never picks a layer draws into the first.
  bool picks = std::regex_search(geometry, layer);
  std::string own = picks ? "bf_layer" : "0";
  std::string in = picks ? "layout(location = 24) flat in int bf_layer;\n" : "";
  if (picks) {
    geometry = std::regex_replace(geometry, layer, "bf_layer");
    geometry = std::regex_replace(
        geometry, start, "$&layout(location = 24) flat out int bf_layer;\n",
        std::regex_constants::format_first_only);
  }
  fragment = std::regex_replace(fragment, start,
                                "$&uniform int bf_wanted;\n" + in,
                                std::regex_constants::format_first_only);
  fragment = std::regex_replace(fragment, body,
                                "$&\nif (" + own + " != bf_wanted) discard;\n",
                                std::regex_constants::format_first_only);
}
// It also runs those programs on the CPU up to the geometry stage, where its
// sine is wrong by up to 0.001. Shaders that multiply it by thousands to get
// random numbers then draw something else. So bring one that is as good as the
// GPU's: reduce to a turn around 0, fold to half of one, and use the series.
static void bringSines(std::string &s) {
  static const std::regex call(R"(\b(sin|cos)[ \t]*\()"),
      start(R"(#version[^\n]*\n)");
  static const char *own = R"(float bf_series(float x) {
  x = x > 1.5707963 ? 3.1415927 - x : x < -1.5707963 ? -3.1415927 - x : x;
  float y = x * x;
  return x + x * y * (-1.6666667e-1 + y * (8.3333333e-3 + y * (-1.9841270e-4 +
      y * (2.7557319e-6 - y * 2.5052108e-8))));
}
float bf_turn(float x) {
  float turns = roundEven(x * 0.15915494);
  precise float left = x - turns * 6.28125;
  left -= turns * 1.9353072e-3;
  return left;
}
float bf_sin(float x) { return bf_series(bf_turn(x)); }
float bf_cos(float x) { return bf_series(bf_turn(x) + 1.5707963); }
#define BF_EACH(f) \
  vec2 f(vec2 v) { return vec2(f(v.x), f(v.y)); } \
  vec3 f(vec3 v) { return vec3(f(v.x), f(v.y), f(v.z)); } \
  vec4 f(vec4 v) { return vec4(f(v.x), f(v.y), f(v.z), f(v.w)); }
BF_EACH(bf_sin)
BF_EACH(bf_cos)
)";
  if (!std::regex_search(s, call))
    return;
  s = std::regex_replace(s, call, "bf_$1(");
  std::smatch version;
  if (std::regex_search(s, version, start))
    s.insert((size_t)(version.position() + version.length()), own);
}
static U program(const std::string &src, const std::string &label, bool emulate,
                 bool &ok) {
  struct Stage {
    U type;
    std::string text;
  };
  std::vector<Stage> stages;
  std::string v = extract(src, "VERTEX"), f = extract(src, "FRAGMENT");
  if (v.empty() || f.empty()) {
    std::cerr << label << " missing stage\n";
    ok = false;
    return 0;
  }
  if (!es31 && !desktop &&
      (v.find("#version 310 es") != v.npos ||
       f.find("#version 310 es") != f.npos)) {
    ok = false;
    std::cerr << label << " skipped: ES 3.1 unavailable\n";
    return 0;
  }
  stages.push_back({0x8B31, v});
  const std::pair<U, const char *> others[] = {
      {0x8E88, "HULL"}, {0x8E87, "DOMAIN"}, {0x8DD9, "GEOMETRY"}};
  for (auto &[type, name] : others) {
    std::string text = extract(src, name);
    if (!text.empty())
      stages.push_back({type, text});
  }
  stages.push_back({0x8B30, f});
  if (stages.size() > 2 && !desktop) {
    ok = false;
    std::cerr << label << " " << (stages.size() - 2)
              << " more stages: this needs --backend opengl\n";
    return 0;
  }
  auto fix = [](std::string &s) {
    if (s.find("#version 300 es") == s.npos && !desktop)
      return;
    const std::string define = "#define UNITY_SUPPORTS_UNIFORM_LOCATION 1";
    size_t p = s.find(define);
    if (p != s.npos)
      s[p + define.size() - 1] = '0';
  };
  for (auto &stage : stages) {
    fix(stage.text);
    if (emulate || desktop)
      stage.text = emu(stage.text);
    if (desktop)
      stage.text = forDesktop(stage.text);
  }
  // The last two are the geometry and fragment stages.
  if (filtersLayers(src)) {
    filterLayers(stages.end()[-2].text, stages.back().text);
    for (auto &stage : stages)
      if (stage.type != 0x8B30)
        bringSines(stage.text);
  }
  U p = glCreateProgram();
  for (auto &stage : stages) {
    U made = shader(stage.type, stage.text, label, ok);
    glAttachShader(p, made);
    glDeleteShader(made); // Once the program is gone.
  }
  glLinkProgram(p);
  I linked = 0;
  glGetProgramiv(p, 0x8B82, &linked);
  if (!linked) {
    I length = 0, n = 0;
    glGetProgramiv(p, 0x8B84, &length);
    std::string z(std::max(1, length), '\0');
    glGetProgramInfoLog(p, (I)z.size(), &n, z.data());
    std::cerr << label << " link: " << z.substr(0, n) << "\n";
    ok = false;
  }
  return p;
}
struct Attr {
  std::string name;
  std::vector<F> x;
};
struct Uni {
  std::string name, type;
  int c, n;
  std::vector<U> x;
};
struct Tex {
  std::string name, kind, format, filter, wrap, compare;
  int w = 1, h = 1, dep = 1;
  std::vector<B> data;
};
struct Raw {
  std::string name;
  U bind = 0;
  std::vector<B> data;
};
struct Draw {
  std::string src, out;
  std::vector<Raw> blocks, ssbos;
  std::vector<Tex> textures;
  int w = 64, h = 64, instances = 1;
  bool mv = false;
  F clear[4] = {0, 0, 0, 0}, depth = 1;
  std::string dt = "off";
  std::vector<U> idx;
  std::vector<Attr> attrs;
  std::vector<Uni> unis;
};
static std::vector<B> hex(const std::string &s) {
  if (s.empty() || s.size() % 2 ||
      s.find_first_not_of("0123456789abcdefABCDEF") != s.npos)
    throw std::runtime_error("expected hexadecimal bytes");
  std::vector<B> bytes;
  for (size_t i = 0; i < s.size(); i += 2)
    bytes.push_back(static_cast<B>(std::stoi(s.substr(i, 2), nullptr, 16)));
  return bytes;
}
struct Objects {
  U program = 0, vao = 0, fb = 0;
  std::vector<U> buffers, textures;
  U buffer() {
    U id = 0;
    glGenBuffers(1, &id);
    buffers.push_back(id);
    return id;
  }
  U texture() {
    U id = 0;
    glGenTextures(1, &id);
    textures.push_back(id);
    return id;
  }
  ~Objects() {
    glUseProgram(0);
    glDeleteProgram(program);
    glDeleteVertexArrays(1, &vao);
    glDeleteFramebuffers(1, &fb);
    glDeleteBuffers((I)buffers.size(), buffers.data());
    glDeleteTextures((I)textures.size(), textures.data());
  }
};
static void checkGl(const char *operation) {
  std::ostringstream errors;
  for (U e; (e = glGetError()) != 0;)
    errors << " 0x" << std::hex << e;
  if (!errors.str().empty())
    throw std::runtime_error(std::string(operation) + " GL error" +
                             errors.str());
}
static void checkFramebuffer() {
  U status = glCheckFramebufferStatus(0x8D40);
  if (status != 0x8CD5) {
    std::ostringstream out;
    out << "framebuffer status 0x" << std::hex << status;
    throw std::runtime_error(out.str());
  }
}
static void validateBindings(U program, const Draw &draw, bool emulation) {
  I count = 0, length = 0;
  glGetProgramiv(program, 0x8B86, &count);
  glGetProgramiv(program, 0x8B87, &length);
  std::string name(std::max(1, length), '\0');
  for (I i = 0; i < count; ++i) {
    I size = 0, used = 0;
    U type = 0;
    glGetActiveUniform(program, (U)i, (I)name.size(), &used, &size, &type,
                       name.data());
    std::string full = name.substr(0, used), base = full;
    if (glGetUniformLocation(program, full.c_str()) < 0 ||
        (emulation && full == "bf_view_id") || full == "bf_wanted")
      continue;
    if (base.size() >= 3 && base.substr(base.size() - 3) == "[0]")
      base.resize(base.size() - 3);
    bool sampler = type == 0x8B5E || type == 0x8B5F || type == 0x8B60 ||
                   type == 0x8B62 || type == 0x8DC1 || type == 0x8DC4 ||
                   type == 0x8DC5 || (type >= 0x8DCA && type <= 0x8DD7);
    if (sampler) {
      for (I element = 0; element < size; ++element) {
        std::string key = full;
        if (size > 1) {
          auto zero = key.find("[0]");
          if (zero != key.npos)
            key.replace(zero, 3, "[" + std::to_string(element) + "]");
        }
        if (std::none_of(
                draw.textures.begin(), draw.textures.end(), [&](const Tex &t) {
                  return t.name == key || (element == 0 && t.name == base);
                }))
          throw std::runtime_error("missing sampler " + key);
      }
    } else if (std::none_of(
                   draw.unis.begin(), draw.unis.end(), [&](const Uni &u) {
                     return u.n >= size && (u.name == base || u.name == full);
                   }))
      throw std::runtime_error("missing uniform " + full);
  }
  glGetProgramiv(program, 0x8A36, &count);
  glGetProgramiv(program, 0x8A35, &length);
  name.resize(std::max(1, length));
  for (I i = 0; i < count; ++i) {
    I used = 0;
    glGetActiveUniformBlockName(program, (U)i, (I)name.size(), &used,
                                name.data());
    std::string block = name.substr(0, used);
    if (std::none_of(draw.blocks.begin(), draw.blocks.end(),
                     [&](const Raw &b) { return b.name == block; }))
      throw std::runtime_error("missing uniform block " + block);
  }
  if (es31) {
    constexpr U storageBlock = 0x92E6, activeResources = 0x92F5,
                bufferBinding = 0x9302;
    glGetProgramInterfaceiv(program, storageBlock, activeResources, &count);
    for (I i = 0; i < count; ++i) {
      I binding = -1;
      glGetProgramResourceiv(program, storageBlock, (U)i, 1, &bufferBinding, 1,
                             nullptr, &binding);
      if (std::none_of(draw.ssbos.begin(), draw.ssbos.end(),
                       [&](const Raw &b) { return b.bind == (U)binding; }))
        throw std::runtime_error("missing storage buffer binding " +
                                 std::to_string(binding));
    }
  }
}
static std::vector<F> run(Draw &d, const std::string &name, bool emulation) {
  while (glGetError()) {
  }
  Objects objects;
  bool ok = true;
  U p = objects.program = program(d.src, name, emulation, ok);
  checkGl("compile/link");
  if (!ok || !p)
    throw std::runtime_error("program unavailable");
  if (!es31 && !d.ssbos.empty())
    throw std::runtime_error("SSBOs require ES 3.1");
  validateBindings(p, d, emulation);
  glUseProgram(p);
  glFrontFace(0x0900); // Clockwise, as Unity sets it.
  glGenVertexArrays(1, &objects.vao);
  glBindVertexArray(objects.vao);
  for (auto &a : d.attrs) {
    int loc = glGetAttribLocation(p, a.name.c_str());
    if (loc < 0)
      continue;
    if (*std::max_element(d.idx.begin(), d.idx.end()) >= a.x.size() / 4)
      throw std::runtime_error("index exceeds attribute " + a.name);
    U b = objects.buffer();
    glBindBuffer(0x8892, b);
    glBufferData(0x8892, a.x.size() * 4, a.x.data(), 0x88E4);
    glEnableVertexAttribArray((U)loc);
    glVertexAttribPointer((U)loc, 4, 0x1406, 0, 16, nullptr);
  }
  U ib = objects.buffer();
  glBindBuffer(0x8893, ib);
  glBufferData(0x8893, d.idx.size() * 4, d.idx.data(), 0x88E4);
  for (auto &u : d.unis) {
    I loc = glGetUniformLocation(p, u.name.c_str());
    if (loc < 0 && u.n > 1)
      loc = glGetUniformLocation(p, (u.name + "[0]").c_str());
    if (loc < 0)
      continue;
    int count = u.n;
    if (u.type == "float") {
      std::vector<F> values(u.x.size());
      std::memcpy(values.data(), u.x.data(), u.x.size() * 4);
      if (u.c == 1)
        glUniform1fv(loc, count, values.data());
      else if (u.c == 2)
        glUniform2fv(loc, count, values.data());
      else if (u.c == 3)
        glUniform3fv(loc, count, values.data());
      else
        glUniform4fv(loc, count, values.data());
    } else if (u.type == "uint") {
      if (u.c == 1)
        glUniform1uiv(loc, count, u.x.data());
      else if (u.c == 2)
        glUniform2uiv(loc, count, u.x.data());
      else if (u.c == 3)
        glUniform3uiv(loc, count, u.x.data());
      else
        glUniform4uiv(loc, count, u.x.data());
    } else {
      std::vector<I> values(u.x.size());
      std::memcpy(values.data(), u.x.data(), u.x.size() * 4);
      const I *x = values.data();
      if (u.c == 1)
        glUniform1iv(loc, count, x);
      else if (u.c == 2)
        glUniform2iv(loc, count, x);
      else if (u.c == 3)
        glUniform3iv(loc, count, x);
      else
        glUniform4iv(loc, count, x);
    }
  }
  int binding = 0;
  for (auto &b : d.blocks) {
    U id = glGetUniformBlockIndex(p, b.name.c_str());
    if (id != 0xFFFFFFFFu) {
      I needed = 0;
      glGetActiveUniformBlockiv(p, id, 0x8A40, &needed);
      if (b.data.size() < (size_t)needed)
        throw std::runtime_error("insufficient bytes for uniform block " +
                                 b.name);
      U q = objects.buffer();
      glBindBuffer(0x8A11, q);
      glBufferData(0x8A11, b.data.size(), b.data.data(), 0x88E4);
      glBindBufferBase(0x8A11, (U)binding, q);
      glUniformBlockBinding(p, id, (U)binding++);
    }
  }
  for (auto &b : d.ssbos) {
    U q = objects.buffer();
    glBindBuffer(0x90D2, q);
    glBufferData(0x90D2, b.data.size(), b.data.data(), 0x88E4);
    glBindBufferBase(0x90D2, b.bind, q);
  }
  int unit = 0;
  for (auto &t : d.textures) {
    I loc = glGetUniformLocation(p, t.name.c_str());
    if (loc < 0)
      continue;
    bool halfFloat = !desktop && t.filter == "linear" &&
                     (t.format == "RGBA32F" || t.format == "R32F") &&
                     !has(glGetString(0x1F03), "GL_OES_texture_float_linear");
    if (halfFloat)
      std::cerr << name << ": using 16-bit float storage for linear texture "
                << t.name << "\n";
    U q = objects.texture();
    U target = t.kind == "2d"        ? 0x0DE1
               : t.kind == "2darray" ? 0x8C1A
               : t.kind == "3d"      ? 0x806F
                                     : 0x8513;
    glActiveTexture(0x84C0 + unit);
    glBindTexture(target, q);
    U fmt = t.format == "RGBA8"      ? 0x8058
            : t.format == "R32F"     ? 0x822E
            : t.format == "DEPTH32F" ? 0x8CAC
                                     : 0x8814;
    if (halfFloat)
      fmt = t.format == "R32F" ? 0x822D : 0x881A;
    U px = t.format == "RGBA8" ? 0x1401 : 0x1406;
    int channels = (t.format == "R32F" || t.format == "DEPTH32F") ? 1 : 4;
    const void *data = t.data.data();
    if (target == 0x8513) {
      size_t face = t.data.size() / 6;
      for (U i = 0; i < 6; i++)
        glTexImage2D(0x8515 + i, 0, fmt, t.w, t.h, 0,
                     t.format == "DEPTH32F" ? 0x1902
                     : channels == 1        ? 0x1903
                                            : 0x1908,
                     px, t.data.data() + i * face);
    } else if (target == 0x0DE1)
      glTexImage2D(target, 0, fmt, t.w, t.h, 0,
                   (t.format == "DEPTH32F" ? 0x1902
                    : channels == 1        ? 0x1903
                                           : 0x1908),
                   px, data);
    else
      glTexImage3D(target, 0, fmt, t.w, t.h, t.dep, 0,
                   (t.format == "DEPTH32F" ? 0x1902
                    : channels == 1        ? 0x1903
                                           : 0x1908),
                   px, data);
    if (t.compare == "compare") {
      glTexParameteri(target, 0x884C, 0x884E);
      glTexParameteri(target, 0x884D, 0x0203);
    }
    I filter = t.filter == "linear" ? 0x2601 : 0x2600,
      wrap = t.wrap == "repeat" ? 0x2901 : 0x812F;
    glTexParameteri(target, 0x2801, filter);
    glTexParameteri(target, 0x2800, filter);
    glTexParameteri(target, 0x2802, wrap);
    glTexParameteri(target, 0x2803, wrap);
    if (target != 0x0DE1)
      glTexParameteri(target, 0x8072, wrap);
    glUniform1i(loc, unit);
    unit++;
  }
  checkGl("resource upload");
  // What the geometry stage takes in, as Direct3D's renderer does it too.
  const bool geometry = desktop && hasStage(d.src, "GEOMETRY"),
             patches = desktop && hasStage(d.src, "HULL");
  I primitive = 4;
  if (patches) {
    glPatchParameteri(0x8E72, 3);
    primitive = 0xE;
  } else if (geometry)
    glGetProgramiv(p, 0x8917, &primitive);
  const int eyes = d.mv ? 2 : 1;
  const bool filtered = filtersLayers(d.src);
  const bool layered = d.mv && !emulation && !filtered;
  glActiveTexture(0x84C0 + unit);
  U color = objects.texture(), depth = objects.texture();
  glBindTexture(0x8C1A, color);
  glTexImage3D(0x8C1A, 0, 0x8814, d.w, d.h, eyes, 0, 0x1908, 0x1406, nullptr);
  glBindTexture(0x8C1A, depth);
  glTexImage3D(0x8C1A, 0, 0x8CAC, d.w, d.h, eyes, 0, 0x1902, 0x1406, nullptr);
  glGenFramebuffers(1, &objects.fb);
  glBindFramebuffer(0x8D40, objects.fb);
  // The geometry stage picks the layer itself.
  auto attach = [&](U point, U texture) {
    if (geometry)
      return glFramebufferTexture(0x8D40, point, texture, 0);
    static auto views = (void (*)(U, U, U, I, I, I))eglGetProcAddress(
        "glFramebufferTextureMultiviewOVR");
    views(0x8D40, point, texture, 0, 0, eyes);
  };
  auto draw = [&] {
    checkGl("attachment setup");
    checkFramebuffer();
    glClear(0x4100);
    glDrawElementsInstanced((U)primitive, (I)d.idx.size(), 0x1405, nullptr,
                            d.instances);
    checkGl("draw");
  };
  glViewport(0, 0, d.w, d.h);
  glDisable(0x0BE2);
  glDisable(0x0B44);
  if (d.dt == "off")
    glDisable(0x0B71);
  else {
    glEnable(0x0B71);
    glDepthFunc(d.dt == "lequal" ? 0x0203 : 0x0206);
  }
  glClearDepthf(d.depth);
  glClearColor(d.clear[0], d.clear[1], d.clear[2], d.clear[3]);
  if (layered) {
    attach(0x8CE0, color);
    attach(0x8D00, depth);
    draw();
    glFramebufferTextureLayer(0x8D40, 0x8D00, 0, 0, 0);
  }
  size_t eyeSize = (size_t)d.w * d.h * 4;
  std::vector<F> pixels(eyes * eyeSize);
  for (int eye = 0; eye < eyes; eye++) {
    glFramebufferTextureLayer(0x8D40, 0x8CE0, color, 0, eye);
    if (!layered) {
      glFramebufferTextureLayer(0x8D40, 0x8D00, depth, 0, eye);
      if (emulation) {
        I loc = glGetUniformLocation(p, "bf_view_id");
        if (loc >= 0)
          glUniform1ui(loc, (U)eye);
      }
      if (filtered)
        glUniform1i(glGetUniformLocation(p, "bf_wanted"), eye);
      draw();
    }
    checkFramebuffer();
    glReadPixels(0, 0, d.w, d.h, 0x1908, 0x1406, pixels.data() + eye * eyeSize);
    checkGl("readback");
  }
  return pixels;
}
static std::vector<B> payload(std::istringstream &in, std::string token,
                              size_t expected = 0) {
  if (token != "file")
    return hex(token);
  std::string path;
  std::streamoff offset = -1;
  size_t size = 0;
  if (!(in >> std::quoted(path) >> offset >> size) || offset < 0 || !size ||
      size > 256 * 1024 * 1024 || (expected && expected != size))
    throw std::runtime_error("invalid file slice");
  std::ifstream file(path, std::ios::binary | std::ios::ate);
  if (!file || offset > file.tellg() || size > (size_t)(file.tellg() - offset))
    throw std::runtime_error("payload slice outside file " + path);
  std::vector<B> data(size);
  file.seekg(offset);
  if (!file.read(reinterpret_cast<char *>(data.data()), size))
    throw std::runtime_error("cannot read payload " + path);
  return data;
}
static void parseCommand(Draw &d, const std::string &key,
                         std::istringstream &in) {
  if (key == "program") {
    std::string path;
    in >> std::quoted(path);
    d.src = read(path);
  } else if (key == "output")
    in >> std::quoted(d.out);
  else if (key == "size")
    in >> d.w >> d.h;
  else if (key == "multiview") {
    I value = -1;
    in >> value;
    if (value != 0 && value != 1)
      throw std::runtime_error("expected 0 or 1");
    d.mv = value == 1;
  } else if (key == "instances")
    in >> d.instances;
  else if (key == "clear")
    in >> d.clear[0] >> d.clear[1] >> d.clear[2] >> d.clear[3];
  else if (key == "depth")
    in >> d.dt >> d.depth;
  else if (key == "indices") {
    I count = 0;
    in >> count;
    if (count < 1 || count > 3000000)
      throw std::runtime_error("invalid index count");
    d.idx.resize(count);
    for (U &value : d.idx)
      in >> value;
  } else if (key == "attr") {
    Attr attr;
    I count = 0;
    in >> attr.name >> count;
    if (count < 1 || count > 1000000)
      throw std::runtime_error("invalid attribute count");
    attr.x.resize((size_t)count * 4);
    for (F &value : attr.x)
      in >> value;
    d.attrs.push_back(std::move(attr));
  } else if (key == "uniform") {
    Uni u{};
    in >> u.name >> u.type >> u.c >> u.n;
    if ((u.type != "float" && u.type != "int" && u.type != "uint") || u.c < 1 ||
        u.c > 4 || u.n < 1 || u.n > 65536)
      throw std::runtime_error("invalid uniform type or size");
    std::string first;
    in >> first;
    u.x.resize((size_t)u.c * u.n);
    if (first == "file") {
      auto data = payload(in, first, u.x.size() * 4);
      std::memcpy(u.x.data(), data.data(), data.size());
    } else {
      std::istringstream word(first);
      char extra;
      if (!(word >> std::hex >> u.x[0]) || word >> extra)
        throw std::runtime_error("invalid uniform word");
      in >> std::hex;
      for (size_t i = 1; i < u.x.size(); ++i)
        in >> u.x[i];
    }
    d.unis.push_back(std::move(u));
  } else if (key == "block" || key == "ssbo") {
    Raw b;
    std::string bytes;
    if (key == "block")
      in >> b.name;
    else
      in >> b.bind;
    in >> bytes;
    b.data = payload(in, bytes);
    (key == "block" ? d.blocks : d.ssbos).push_back(std::move(b));
  } else if (key == "texture") {
    Tex t;
    std::string bytes;
    in >> t.name >> t.kind >> t.format >> t.w >> t.h >> t.dep >> t.filter >>
        t.wrap >> t.compare >> bytes;
    bool shadow = t.compare == "compare", cube = t.kind == "cube";
    if ((t.kind != "2d" && t.kind != "2darray" && t.kind != "3d" && !cube) ||
        (t.filter != "point" && t.filter != "linear") ||
        (t.wrap != "repeat" && t.wrap != "clamp") ||
        (!shadow && t.compare != "plain") || t.w < 1 || t.h < 1 || t.dep < 1 ||
        t.w > 16384 || t.h > 16384 || t.dep > 16384 ||
        (t.kind == "2d" && t.dep != 1) ||
        (cube && (t.dep != 6 || t.w != t.h)) ||
        (shadow && (t.format != "DEPTH32F" || t.kind == "3d")))
      throw std::runtime_error("invalid texture descriptor");
    size_t stride =
        t.format == "RGBA32F" ? 16
        : t.format == "RGBA8" || t.format == "R32F" || t.format == "DEPTH32F"
            ? 4
            : 0;
    size_t length = (size_t)t.w * t.h * t.dep * stride;
    if (!stride || (bytes != "file" && length * 2 != bytes.size()))
      throw std::runtime_error("texture data size mismatch");
    t.data = payload(in, bytes, length);
    d.textures.push_back(std::move(t));
  } else
    throw std::runtime_error("unknown command " + key);
  if (in.fail())
    throw std::runtime_error("missing or invalid argument for " + key);
  std::string extra;
  if (in >> extra)
    throw std::runtime_error("extra argument for " + key);
}
static int jobs(const std::string &path, bool compileOnly,
                bool forceEmulation) {
  std::ifstream in(path);
  if (!in) {
    std::cerr << "cannot open job " << path << "\n";
    return 2;
  }
  int failures = 0, number = 0, lineNumber = 0;
  bool active = false;
  Draw d;
  std::string line, error;
  auto finish = [&] {
    std::string label = "draw " + std::to_string(++number);
    bool layered = desktop && hasStage(d.src, "GEOMETRY");
    bool em = d.mv && !layered && (forceEmulation || !realMv);
    std::cout << label << " mode="
              << (em        ? "emulated"
                  : !d.mv   ? "single_eye"
                  : !layered ? "real_multiview"
                  : filtersLayers(d.src) ? "filtered_layers"
                                         : "layered_geometry")
              << "\n";
    try {
      if (!error.empty())
        throw std::runtime_error(error);
      if (compileOnly) {
        bool ok = true;
        Objects obj;
        obj.program = program(d.src, label, em, ok);
        checkGl("compile/link");
        if (!ok)
          throw std::runtime_error("program unavailable");
        return;
      }
      if (d.out.empty() || d.w < 1 || d.h < 1 || (size_t)d.w * d.h > 16777216 ||
          d.instances < 1 || d.idx.empty() ||
          (d.dt != "off" && d.dt != "lequal" && d.dt != "gequal"))
        throw std::runtime_error(
            "invalid output, target, indices, instances or depth mode");
      I units = 0;
      glGetIntegerv(0x8B4D, &units);
      if (d.textures.size() >= (size_t)units)
        throw std::runtime_error("too many textures");
      auto pixels = run(d, label, em);
      std::ofstream out(d.out, std::ios::binary | std::ios::trunc);
      out.write(reinterpret_cast<const char *>(pixels.data()),
                pixels.size() * sizeof(F));
      out.close();
      if (!out)
        throw std::runtime_error("output write failed: " + d.out);
    } catch (const std::exception &e) {
      // Leave an empty output where possible so an old image cannot count as
      // success.
      if (!compileOnly && !d.out.empty()) {
        std::ofstream empty(d.out, std::ios::binary | std::ios::trunc);
      }
      std::cerr << label << ": " << e.what() << "\n";
      ++failures;
    }
  };
  while (std::getline(in, line)) {
    ++lineNumber;
    std::istringstream command(line);
    std::string key;
    command >> key;
    if (key.empty() || key[0] == '#')
      continue;
    if (key == "draw") {
      if (active) {
        error = "missing end";
        finish();
      }
      active = true;
      d = Draw{};
      error.clear();
    } else if (!active) {
      std::cerr << "line " << lineNumber << ": expected draw\n";
      ++failures;
    } else if (key == "end") {
      finish();
      active = false;
    } else
      try {
        parseCommand(d, key, command);
      } catch (const std::exception &e) {
        if (error.empty())
          error = "line " + std::to_string(lineNumber) + ": " + e.what();
      }
  }
  if (active) {
    error = "missing end";
    finish();
  }
  if (!number) {
    std::cerr << "job contains no draws\n";
    return 2;
  }
  return failures ? 1 : 0;
}
static int compileDir(const std::string &dir, bool emuMode) {
  DIR *x = opendir(dir.c_str());
  if (!x) {
    std::cerr << "cannot open corpus directory " << dir << "\n";
    return 2;
  }
  int real = 0, emulated = 0, skipped = 0, failed = 0, single = 0;
  while (auto *e = readdir(x)) {
    std::string n = e->d_name;
    if (n.size() < 4 || n.substr(n.size() - 4) != ".txt")
      continue;
    std::string src = read(dir + "/" + n);
    bool is31 = src.find("#version 310 es") != src.npos;
    bool mv = src.find("GL_OVR_multiview2") != src.npos;
    if (is31 && !es31 && !desktop) {
      std::cout << n << " SKIPPED_ES31\n";
      skipped++;
      continue;
    }
    bool em = mv && (emuMode || !realMv);
    bool ok = true;
    U p = program(src, n, em, ok);
    try {
      checkGl("compile/link");
    } catch (const std::exception &error) {
      std::cerr << n << ": " << error.what() << "\n";
      ok = false;
    }
    if (ok) {
      if (mv) {
        if (em)
          emulated++;
        else
          real++;
      } else
        single++;
    } else
      failed++;
    if (p)
      glDeleteProgram(p);
  }
  closedir(x);
  std::cout << "real_multiview=" << real << " emulated=" << emulated
            << " skipped_es31=" << skipped << " failed=" << failed
            << " single_eye=" << single << "\n";
  return failed ? 1 : 0;
}
int main(int argc, char **argv) {
  if (argc < 3) {
    std::cerr
        << "usage: Runner LIBDIR "
           "[--backend vulkan|metal|direct|default|opengl] "
           "[--emulate] (--probe|--compile-dir DIR|--compile-only JOB|JOB)\n";
    return 2;
  }
  std::string dir = argv[1], backend = "auto";
  int index = 2;
  bool forceEmulation = false;
  while (index < argc) {
    std::string option = argv[index];
    if (option == "--backend" && index + 1 < argc) {
      backend = argv[index + 1];
      index += 2;
    } else if (option == "--emulate") {
      forceEmulation = true;
      ++index;
    } else
      break;
  }
  if (index >= argc)
    return 2;
  if (!load(dir, backend))
    return 2;
  auto getPlatform = desktop ? nullptr
                             : (E(*)(U, E, const I *))eglGetProcAddress(
                                   "eglGetPlatformDisplayEXT");
  auto init = [&](const std::string &candidate) {
    // EGL_ANGLE_platform_angle, _vulkan, _metal and _device_type_swiftshader.
    constexpr I vulkan[] = {0x3203, 0x3450, 0x3209, 0x3487, 0x3038};
    constexpr I metal[] = {0x3203, 0x3489, 0x3038};
    std::cout << "backend=" << candidate << std::endl;
    if (candidate == "vulkan" || candidate == "metal")
      display = getPlatform ? getPlatform(0x3202, nullptr,
                                          candidate == "metal" ? metal : vulkan)
                            : nullptr;
    else
      display = eglGetDisplay(nullptr);
    if (display && context(display))
      return true;
    std::cerr << "backend " << candidate
              << " could not create an ES 3 context\n";
    return false;
  };
  bool initialized = false;
  if (desktop) {
    std::cout << "backend=opengl" << std::endl;
    initialized = desktopContext();
    if (!initialized)
      std::cerr << "backend opengl could not create an OpenGL 4.1 context\n";
  } else if (backend == "auto")
    initialized = init("vulkan") || init("metal") || init("default");
  else if (backend == "vulkan" || backend == "metal" || backend == "default" ||
           backend == "direct")
    initialized = init(backend);
  else {
    std::cerr << "unknown backend " << backend << "\n";
    return 2;
  }
  if (!initialized)
    return 2;
  std::string mode = argv[index++];
  if (mode == "--probe" && index == argc)
    return 0;
  if (mode == "--compile-dir" && index + 1 == argc)
    return compileDir(argv[index], forceEmulation);
  if (mode == "--compile-only" && index + 1 == argc)
    return jobs(argv[index], true, forceEmulation);
  if (index == argc && !mode.empty() && mode[0] != '-')
    return jobs(mode, false, forceEmulation);
  return 2;
}
