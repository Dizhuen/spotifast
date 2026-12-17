# CMake toolchain file for LG webOS 3.5 (ARMv7 Cortex-A9, softfp ABI + NEON/VFPv3).
# Used for cross-compiling native C/C++ dependencies such as libprojectM.

set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR arm)

if(DEFINED ENV{WEBOS_SDK} AND NOT "$ENV{WEBOS_SDK}" STREQUAL "")
    set(_webos_sdk "$ENV{WEBOS_SDK}")
else()
    message(FATAL_ERROR "WEBOS_SDK environment variable must be set (source packaging/webos/webos-env.sh).")
endif()

set(_webos_sysroot "${_webos_sdk}/arm-webos-linux-gnueabi/sysroot")
if(NOT EXISTS "${_webos_sysroot}")
    message(FATAL_ERROR "webOS sysroot not found at: ${_webos_sysroot}")
endif()

set(CMAKE_SYSROOT "${_webos_sysroot}")
set(CMAKE_FIND_ROOT_PATH "${_webos_sysroot}")

set(CMAKE_C_COMPILER "${_webos_sdk}/bin/arm-webos-linux-gnueabi-gcc")
set(CMAKE_CXX_COMPILER "${_webos_sdk}/bin/arm-webos-linux-gnueabi-g++")
set(CMAKE_AR "${_webos_sdk}/bin/arm-webos-linux-gnueabi-ar" CACHE FILEPATH "Archiver")
set(CMAKE_RANLIB "${_webos_sdk}/bin/arm-webos-linux-gnueabi-ranlib" CACHE FILEPATH "Ranlib")

set(_webos_arch_flags "-O3 -march=armv7-a -mtune=cortex-a9 -mfpu=neon-vfpv3 -mfloat-abi=softfp -ffunction-sections -fdata-sections")
set(CMAKE_C_FLAGS_INIT "${_webos_arch_flags}")
set(CMAKE_CXX_FLAGS_INIT "${_webos_arch_flags}")

set(CMAKE_EXE_LINKER_FLAGS_INIT "-static-libstdc++")
set(CMAKE_SHARED_LINKER_FLAGS_INIT "-static-libstdc++")

set(ENV{PKG_CONFIG_ALLOW_CROSS} "1")
set(ENV{PKG_CONFIG_SYSROOT_DIR} "${_webos_sysroot}")
set(ENV{PKG_CONFIG_LIBDIR} "${_webos_sysroot}/usr/lib/pkgconfig:${_webos_sysroot}/usr/share/pkgconfig")

set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
