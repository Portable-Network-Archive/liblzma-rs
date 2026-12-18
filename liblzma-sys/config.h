// Configuration values for `liblzma`

// tell `liblzma` to look for standard C99 headers
#define HAVE_STDINT_H 1
#define HAVE_STDBOOL_H 1
#define HAVE_STRING_H 1

// enable encoders/decoders
#define HAVE_DECODER_LZMA1 1
#define HAVE_DECODER_LZMA2 1
#define HAVE_ENCODER_LZMA1 1
#define HAVE_ENCODER_LZMA2 1
#define HAVE_DECODER_LZ 1
#define HAVE_ENCODER_LZ 1
#define HAVE_DECODER_ARM 1
#define HAVE_ENCODER_ARM 1
#define HAVE_DECODER_ARM64 1
#define HAVE_ENCODER_ARM64 1
#define HAVE_DECODER_ARMTHUMB 1
#define HAVE_ENCODER_ARMTHUMB 1
#define HAVE_DECODER_DELTA 1
#define HAVE_ENCODER_DELTA 1
#define HAVE_DECODER_IA64 1
#define HAVE_ENCODER_IA64 1
#define HAVE_DECODER_POWERPC 1
#define HAVE_ENCODER_POWERPC 1
#define HAVE_DECODER_RISCV 1
#define HAVE_ENCODER_RISCV 1
#define HAVE_DECODER_SPARC 1
#define HAVE_ENCODER_SPARC 1
#define HAVE_DECODER_X86 1
#define HAVE_ENCODER_X86 1

// enable checksums
#define HAVE_CHECK_SHA256 1
#define HAVE_CHECK_CRC64 1
#define HAVE_CHECK_CRC32 1

// enable other liblzma stuff
#define HAVE_MF_BT2 1
#define HAVE_MF_BT3 1
#define HAVE_MF_BT4 1
#define HAVE_MF_HC3 1
#define HAVE_MF_HC4 1

#ifndef TUKLIB_FAST_UNALIGNED_ACCESS
// ARM64EC also defines _M_X64.
#  if defined(__aarch64__) || defined(__arm64__) || defined(_M_ARM64) || defined(_M_ARM64EC)
#    if defined(_MSC_VER) || (defined(__ARM_FEATURE_UNALIGNED) \
                             && (!defined(__GNUC__) || defined(__clang__)))
#      define TUKLIB_FAST_UNALIGNED_ACCESS 1
#    elif defined(LIBLZMA_RS_PROBE_UNALIGNED) && defined(__ARM_FEATURE_UNALIGNED)
#      define LIBLZMA_RS_CHECK_UNALIGNED 1
#    endif
#  elif defined(__i386__) || defined(__i386) \
        || defined(__x86_64__) || defined(__x86_64) || defined(__amd64) \
        || defined(_M_IX86) || defined(_M_X64)
#    define TUKLIB_FAST_UNALIGNED_ACCESS 1
#  elif defined(__powerpc64__) || defined(__ppc64__) || defined(__PPC64__) \
        || (defined(_ARCH_PPC64) && defined(__64BIT__))
#    define TUKLIB_FAST_UNALIGNED_ACCESS 1
#  elif defined(WORDS_BIGENDIAN) && (defined(__powerpc__) || defined(__ppc__) \
                                     || defined(__PPC__) || defined(_ARCH_PPC))
#    define TUKLIB_FAST_UNALIGNED_ACCESS 1
#  elif (defined(__arm__) || defined(_M_ARM)) \
        && (defined(__ARM_FEATURE_UNALIGNED) || defined(_MSC_VER))
#    define TUKLIB_FAST_UNALIGNED_ACCESS 1
#  elif defined(__riscv) && (defined(__riscv_misaligned_fast) || defined(_MSC_VER))
#    define TUKLIB_FAST_UNALIGNED_ACCESS 1
#  elif defined(LIBLZMA_RS_PROBE_UNALIGNED) && defined(__loongarch__)
#    define LIBLZMA_RS_CHECK_UNALIGNED 1
#  endif
#endif
