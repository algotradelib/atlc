# What every C++ test target of the project shares: C++17, the installed algotradelib, Eigen, floating-point
# contraction off (the runtime and the generated headers turn it off with a pragma on Clang; GCC and MSVC
# need a flag), warnings, and AddressSanitizer with UndefinedBehaviorSanitizer when ATLC_SANITIZE is on.

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
  set(CMAKE_BUILD_TYPE Release)
endif()

option(ATLC_SANITIZE "Build with AddressSanitizer and UndefinedBehaviorSanitizer" OFF)

find_package(algotradelib CONFIG REQUIRED)

# Eigen, for `--indicators naive` (roll_ols) and the tests' own C++: an installed Eigen, else Eigen 3.4.1 fetched. No
# version is asked: Eigen 5's config refuses a request for 3.x. Only the sources are fetched; Eigen's own CMake project
# (tests, BLAS and Fortran probes) is not run.
find_package(Eigen3 CONFIG QUIET)
if(NOT TARGET Eigen3::Eigen)
  if(CMAKE_VERSION VERSION_LESS 3.24)
    message(FATAL_ERROR "No Eigen found, and fetching it needs CMake 3.24 or newer: install Eigen and add its prefix to CMAKE_PREFIX_PATH")
  endif()
  include(FetchContent)
  FetchContent_Declare(eigen3
    URL https://gitlab.com/libeigen/eigen/-/archive/3.4.1/eigen-3.4.1.tar.gz
    URL_HASH SHA256=b93c667d1b69265cdb4d9f30ec21f8facbbe8b307cf34c0b9942834c6d4fdbe2
    DOWNLOAD_EXTRACT_TIMESTAMP ON
    SOURCE_SUBDIR no-cmake-project)
  FetchContent_MakeAvailable(eigen3)
  add_library(Eigen3::Eigen INTERFACE IMPORTED)
  set_target_properties(Eigen3::Eigen PROPERTIES INTERFACE_INCLUDE_DIRECTORIES "${eigen3_SOURCE_DIR}")
endif()

# Whether this algotradelib declares backtest::MeasureInput, which `measures {}` reads: the tests of measures are
# built only where it does, and otherwise say so with ATLC_PENDING_MEASURES, which tests/cpp.rs prints.
include(CheckCXXSourceCompiles)
set(CMAKE_REQUIRED_LIBRARIES algotradelib::algotradelib)
check_cxx_source_compiles(
  "#include <algotradelib/backtest>\nint main() { return sizeof(algotradelib::backtest::MeasureInput) > 0 ? 0 : 1; }"
  ATLC_HAS_MEASURE_INPUT)
# Whether this algotradelib's bars carry `top_of_book_`, which the book fields read: their test is built only where
# they do, and otherwise says so with ATLC_PENDING_BOOK.
check_cxx_source_compiles(
  "#include <algotradelib/strategy>\nint main() { algotradelib::strategy::BarEvent bar; return bar.top_of_book_ ? 1 : 0; }"
  ATLC_HAS_TOP_OF_BOOK)
unset(CMAKE_REQUIRED_LIBRARIES)
set(ATLC_PENDING_MEASURES "ATLC_PENDING: this algotradelib has no backtest::MeasureInput, so the tests of measures are not built")
set(ATLC_PENDING_BOOK "ATLC_PENDING: this algotradelib's bars have no top_of_book_, so the test of the book fields is not built")

# Adds the flags above to `target`.
function(atlc_test_target target)
  target_link_libraries(${target} PRIVATE algotradelib::algotradelib Eigen3::Eigen)
  target_compile_options(${target} PRIVATE
    $<$<CXX_COMPILER_ID:GNU>:-ffp-contract=off>
    $<$<CXX_COMPILER_ID:MSVC>:/fp:precise /W4>
    $<$<NOT:$<CXX_COMPILER_ID:MSVC>>:-Wall -Wextra>)
  if(ATLC_SANITIZE)
    if(MSVC)
      message(FATAL_ERROR "ATLC_SANITIZE: AddressSanitizer with UndefinedBehaviorSanitizer needs Clang or GCC")
    endif()
    target_compile_options(${target} PRIVATE -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer)
    target_link_options(${target} PRIVATE -fsanitize=address,undefined)
  endif()
endfunction()
