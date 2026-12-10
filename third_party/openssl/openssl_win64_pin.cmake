# The Windows build ships the build PC's libcrypto, so it ships only the pinned one:
# the configure stops unless OPENSSL_BIN_DIR's libcrypto-3-x64.dll hashes to
# openssl_win64_pin.txt. libssl is not shipped: nothing in the bundle imports or loads
# it (TLS is rustls; dumpbin and a byte scan of every PE in a Nov 24 2026 build).
# Sets HOLLOW_LIBCRYPTO_DLL and HOLLOW_OPENSSL_VERSION.
set(OPENSSL_BIN_DIR "C:/Program Files/OpenSSL-Win64/bin")
file(STRINGS "${CMAKE_CURRENT_LIST_DIR}/openssl_win64_pin.txt" _hollow_ossl_pin REGEX "^[0-9]")
list(LENGTH _hollow_ossl_pin _hollow_ossl_count)
string(REGEX MATCH "^([0-9]+\\.[0-9]+\\.[0-9]+)[ \t]+([0-9a-f]+)" _hollow_ossl_m "${_hollow_ossl_pin}")
set(HOLLOW_OPENSSL_VERSION "${CMAKE_MATCH_1}")
set(_hollow_ossl_sha256 "${CMAKE_MATCH_2}")
string(LENGTH "${_hollow_ossl_sha256}" _hollow_ossl_len)
if(NOT _hollow_ossl_count EQUAL 1 OR NOT _hollow_ossl_len EQUAL 64)
  message(FATAL_ERROR "third_party/openssl/openssl_win64_pin.txt needs exactly one '<version> <sha256>' line")
endif()

set(HOLLOW_LIBCRYPTO_DLL "${OPENSSL_BIN_DIR}/libcrypto-3-x64.dll")
if(NOT EXISTS "${HOLLOW_LIBCRYPTO_DLL}")
  message(FATAL_ERROR "${HOLLOW_LIBCRYPTO_DLL} not found: install Win64 OpenSSL ${HOLLOW_OPENSSL_VERSION} (BUILDING.md)")
endif()
file(SHA256 "${HOLLOW_LIBCRYPTO_DLL}" _hollow_ossl_got)
if(NOT "${_hollow_ossl_got}" STREQUAL "${_hollow_ossl_sha256}")
  message(FATAL_ERROR
    "${HOLLOW_LIBCRYPTO_DLL} has sha256 ${_hollow_ossl_got}, not the pinned OpenSSL "
    "${HOLLOW_OPENSSL_VERSION} (${_hollow_ossl_sha256}). Install that version, or after an "
    "OpenSSL upgrade put the new version and digest in third_party/openssl/openssl_win64_pin.txt.")
endif()
message(STATUS "OpenSSL pinned: ${HOLLOW_OPENSSL_VERSION} libcrypto sha256 ${_hollow_ossl_sha256}")
