#!/usr/bin/env bash
# Build the TensorFlow Lite C library (tensorflowlite_c.dll) that pamflow-engine
# loads for BirdNET, from TensorFlow's official source, on Windows x64 with MSVC.
#
#   bash tools/tflite/build_windows.sh [work folder]     (from the repository root, in Git Bash)
#
# Needs git, CMake >= 3.16 and Visual Studio 2022 (C++ workload). Takes a while: CMake
# fetches abseil, eigen, flatbuffers, XNNPACK ... The result is copied to
# vendor/tflite/windows-x64/ together with BUILD.txt (source, settings, checksum).
#
# The C/C++ runtime is linked statically (/MT), so the DLL needs nothing from the
# Microsoft Visual C++ Redistributable: it can sit next to the engine on any Windows 10/11.
# Same TensorFlow version as the Python reference pamflow uses (2.21.0).
set -euo pipefail
TAG=v2.21.0
WORK=${1:-spikes/birdnet/tflite}
SRC="$WORK/src"
BUILD="$WORK/build-mt"
OUT=vendor/tflite/windows-x64
mkdir -p "$WORK" "$OUT"
if [ ! -d "$SRC/.git" ]; then
  git -c core.longpaths=true clone --depth 1 --branch "$TAG" https://github.com/tensorflow/tensorflow.git "$SRC"
fi
# MSVC: in model_building.h, `friend class Tensor;` inside Buffer binds to a
# different Tensor because model_builder::Tensor is not declared yet (error
# C2248 in Tensor(Buffer)). Declare it up front, next to `class Graph;`.
MB="$SRC/tensorflow/lite/core/model_building.h"
if ! grep -q "^class Tensor;$" "$MB"; then
  sed -i 's/^class Graph;$/class Graph;\nclass Tensor;/' "$MB"
fi
# Windows DLL exports: lite/CMakeLists.txt adds TFL_STATIC_LIBRARY_BUILD to
# everything when BUILD_SHARED_LIBS is off, which empties TFL_CAPI_EXPORT, so
# tensorflowlite_c.dll exports nothing. Skip it when the C library is a DLL.
LC="$SRC/tensorflow/lite/CMakeLists.txt"
sed -i 's/^if (NOT BUILD_SHARED_LIBS)$/if (NOT BUILD_SHARED_LIBS AND NOT TFLITE_C_BUILD_SHARED_LIBS)/' "$LC"
grep -q "NOT BUILD_SHARED_LIBS AND NOT TFLITE_C_BUILD_SHARED_LIBS" "$LC"
# TENSORFLOW_SOURCE_DIR: without it TFLite's CMake downloads its own pinned
# TensorFlow (v2.19.0 in the 2.21.0 source), a second copy of another version.
# CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded (+ policy CMP0091 for the fetched
# projects): the static runtime, /MT.
cmake -S "$SRC/tensorflow/lite/c" -B "$BUILD" -A x64 \
  -DTENSORFLOW_SOURCE_DIR="$(cd "$SRC" && pwd -W)" \
  -DCMAKE_BUILD_TYPE=Release -DTFLITE_ENABLE_XNNPACK=ON \
  -DCMAKE_POLICY_DEFAULT_CMP0091=NEW -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded \
  -DABSL_MSVC_STATIC_RUNTIME=ON
cmake --build "$BUILD" --config Release -j 8
cp "$BUILD/Release/tensorflowlite_c.dll" "$OUT/"
# licenses that go with the file: TensorFlow's, and those of the libraries built into it
cp "$SRC/LICENSE" "$OUT/LICENSE.txt"
licenses() {
  for dep in abseil-cpp:LICENSE cpuinfo:LICENSE eigen:COPYING.MPL2 eigen:COPYING.BSD eigen:COPYING.APACHE              farmhash:COPYING fft2d:readme.txt flatbuffers:LICENSE FP16-source:LICENSE FXdiv-source:LICENSE              gemmlowp:LICENSE ml_dtypes:LICENSE pthreadpool-source:LICENSE ruy:LICENSE xnnpack:LICENSE; do
    dir=${dep%%:*}; file=${dep#*:}
    echo "================================================================================"
    echo "${dir%-source} ($file)"
    echo "================================================================================"
    cat "$BUILD/$dir/$file"
    echo
  done
}
licenses > "$OUT/THIRD_PARTY_LICENSES.txt"
COMMIT=$(git -C "$SRC" rev-parse HEAD)
{
  echo "tensorflowlite_c.dll for Windows x64, built by tools/tflite/build_windows.sh"
  echo "TensorFlow $TAG ($COMMIT), tensorflow/lite/c, Release, XNNPACK on"
  echo "C/C++ runtime: static (/MT); no Visual C++ Redistributable needed"
  echo "Patches: see the script (model_building.h forward declaration; DLL exports)"
  echo "Built: $(date -u +%Y-%m-%d) with $(cmake --version | head -1)"
  echo "SHA-256: $(sha256sum "$OUT/tensorflowlite_c.dll" | cut -d' ' -f1)"
  echo "Size: $(stat -c %s "$OUT/tensorflowlite_c.dll") bytes"
  echo "Licenses: TensorFlow, Apache 2.0 (LICENSE.txt); libraries built into it (THIRD_PARTY_LICENSES.txt)"
} > "$OUT/BUILD.txt"
cat "$OUT/BUILD.txt"
