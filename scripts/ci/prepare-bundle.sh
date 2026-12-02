#!/usr/bin/env bash
# Prépare les fichiers lourds du bundle pour une cible de compilation :
#   * ffmpeg, embarqué comme sidecar (un binaire par plateforme) ;
#   * le modèle Whisper « Small », embarqué comme ressource.
#
# Dans le dépôt, ces fichiers sont stockés avec Git LFS. La CI ne les récupère pas
# (le quota de bande passante LFS gratuit serait vite épuisé) : ils sont téléchargés
# ici depuis leurs sources d'origine, puis vérifiés par empreinte SHA-256. Une empreinte
# fixée dans le script garantit que la CI embarque exactement le fichier attendu, même
# si quelqu'un remplaçait le fichier distant.
#
# Usage : bash scripts/ci/prepare-bundle.sh <target-triple>
set -euo pipefail

TARGET="${1:?Usage : prepare-bundle.sh <target-triple>}"

# Builds statiques de ffmpeg : https://github.com/eugeneware/ffmpeg-static/releases
FFMPEG_RELEASE="b6.1.1"

case "$TARGET" in
    x86_64-pc-windows-msvc)
        FFMPEG_ASSET="win32-x64"
        FFMPEG_SHA256="8883a3dffbd0a16cf4ef95206ea05283f78908dbfb118f73c83f4951dcc06d77"
        EXE=".exe" ;;
    aarch64-apple-darwin)
        FFMPEG_ASSET="darwin-arm64"
        FFMPEG_SHA256="8923876afa8db5585022d7860ec7e589af192f441c56793971276d450ed3bbfa"
        EXE="" ;;
    x86_64-apple-darwin)
        FFMPEG_ASSET="darwin-x64"
        FFMPEG_SHA256="929b375c1182d956c51f7ac25e0b2b0411fb01f6f407aa15c9758efeb4242106"
        EXE="" ;;
    x86_64-unknown-linux-gnu)
        FFMPEG_ASSET="linux-x64"
        FFMPEG_SHA256="bfe8a8fc511530457b528c48d77b5737527b504a3797a9bc4866aeca69c2dffa"
        EXE="" ;;
    *)
        echo "Cible non gérée : $TARGET" >&2
        exit 1 ;;
esac

MODEL_URL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin"
MODEL_SHA256="1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FFMPEG="$ROOT/src-tauri/binaries/ffmpeg-$TARGET$EXE"
MODEL="$ROOT/src-tauri/models/ggml-small.bin"

# Empreinte SHA-256 d'un fichier (`sha256sum` sous Linux/Windows, `shasum` sous macOS)
sha256() {
    if command -v sha256sum > /dev/null; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

# Échoue si l'empreinte ne correspond pas
verify() {
    local file="$1" expected="$2" actual
    actual="$(sha256 "$file")"

    if [ "$actual" != "$expected" ]; then
        echo "Empreinte invalide pour $file" >&2
        echo "  attendue : $expected" >&2
        echo "  obtenue  : $actual" >&2
        exit 1
    fi
}

# --- ffmpeg -------------------------------------------------------------------
echo "ffmpeg $FFMPEG_RELEASE ($FFMPEG_ASSET) -> $FFMPEG"

ARCHIVE="$(mktemp)"
curl -fsSL --retry 3 -o "$ARCHIVE" \
    "https://github.com/eugeneware/ffmpeg-static/releases/download/$FFMPEG_RELEASE/ffmpeg-$FFMPEG_ASSET.gz"
verify "$ARCHIVE" "$FFMPEG_SHA256"

mkdir -p "$(dirname "$FFMPEG")"
gunzip -c "$ARCHIVE" > "$FFMPEG"
chmod +x "$FFMPEG"
rm -f "$ARCHIVE"

# Papotext dépend de ces filtres (voir FILE_FILTERS, REALTIME_FILTERS et
# detect_silences dans audio.rs) : on refuse un ffmpeg qui n'en aurait pas un
FILTERS="$("$FFMPEG" -hide_banner -filters)"
for filter in highpass lowpass afftdn acompressor loudnorm silencedetect; do
    if ! grep -qw "$filter" <<< "$FILTERS"; then
        echo "Le filtre ffmpeg « $filter » est absent de ce build" >&2
        exit 1
    fi
done

# --- Modèle Small ---------------------------------------------------------------
# Peut déjà être là grâce au cache de la CI : on ne le retélécharge que s'il manque
# ou s'il est invalide (après un checkout sans LFS, c'est un petit fichier pointeur)
if [ -f "$MODEL" ] && [ "$(sha256 "$MODEL")" = "$MODEL_SHA256" ]; then
    echo "Modèle Small déjà présent (cache)"
else
    echo "Téléchargement du modèle Small -> $MODEL"
    mkdir -p "$(dirname "$MODEL")"
    curl -fSL --retry 3 -o "$MODEL" "$MODEL_URL"
    verify "$MODEL" "$MODEL_SHA256"
fi

echo "Bundle prêt pour $TARGET"
