# WinPR 3.35.0 otherwise builds the POSIX Remote Credential Guard transport
# on Windows when native SSPI is off. This test never requests RCG.
if(CMAKE_CURRENT_SOURCE_DIR STREQUAL CMAKE_SOURCE_DIR)
  function(loopback_tsssp)
    set_source_files_properties(
      "${CMAKE_SOURCE_DIR}/winpr/libwinpr/sspi/TSSSP/tsssp.c"
      TARGET_DIRECTORY winpr PROPERTIES COMPILE_DEFINITIONS WITH_NATIVE_SSPI)
  endfunction()
  cmake_language(DEFER CALL loopback_tsssp)
endif()
