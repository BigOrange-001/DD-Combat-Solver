#pragma once
#include <windows.h>
#include <bcrypt.h>
#pragma comment(lib, "bcrypt.lib")
// Original local read-only SHA-256 helper shared by identity and audit observers.
namespace file_hash {
// Parent-only evidence binding; callers retain the original bytes independently.
bool Memory(const void* data, ULONG bytes, char (&out)[65]) {
    BCRYPT_ALG_HANDLE alg{};
    BYTE digest[32]{};
    if (BCryptOpenAlgorithmProvider(&alg,BCRYPT_SHA256_ALGORITHM,nullptr,0) < 0) return false;
    const bool ok = BCryptHash(alg,nullptr,0,static_cast<PUCHAR>(const_cast<void*>(data)),bytes,digest,sizeof(digest)) >= 0;
    BCryptCloseAlgorithmProvider(alg,0);
    if (ok) for (unsigned i = 0; i < 32; ++i) {
        constexpr char hex[] = "0123456789abcdef";
        out[2*i] = hex[digest[i]>>4]; out[2*i+1] = hex[digest[i]&15];
    }
    out[64] = 0; return ok;
}
bool Hash(HANDLE file, char (&out)[65]) {
    BCRYPT_ALG_HANDLE alg{};
    BCRYPT_HASH_HANDLE hash{};
    if (BCryptOpenAlgorithmProvider(&alg, BCRYPT_SHA256_ALGORITHM, nullptr, 0) < 0) return false;
    bool ok = BCryptCreateHash(alg, &hash, nullptr, 0, nullptr, 0, 0) >= 0;
    BYTE buffer[65536], digest[32];
    DWORD count = 0;
    while (ok) {
        if (!ReadFile(file, buffer, sizeof(buffer), &count, nullptr)) { ok = false; break; }
        if (!count) break;
        ok = BCryptHashData(hash, buffer, count, 0) >= 0;
    }
    if (ok) ok = BCryptFinishHash(hash, digest, sizeof(digest), 0) >= 0;
    if (hash) BCryptDestroyHash(hash);
    BCryptCloseAlgorithmProvider(alg, 0);
    if (ok) for (int i = 0; i < 32; ++i) {
        constexpr char hex[] = "0123456789abcdef";
        out[2*i] = hex[digest[i] >> 4]; out[2*i+1] = hex[digest[i] & 15];
    }
    out[64] = 0;
    return ok;
}
}
