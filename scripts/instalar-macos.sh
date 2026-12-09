#!/bin/bash
# Instala (o actualiza) MultiWorkIA en /Applications y desinstala la versión antigua «Cafetera».
set -euo pipefail
cd "$(dirname "$0")/.."

# 1. Herramientas necesarias
if ! xcode-select -p >/dev/null 2>&1; then
  xcode-select --install || true
  echo "👉 Acepta la instalación de las herramientas de Xcode y, cuando termine, vuelve a ejecutar este script."
  exit 1
fi
if ! command -v cargo >/dev/null 2>&1; then
  if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  fi
  source "$HOME/.cargo/env"
fi

# 2. Compilar y empaquetar
bash scripts/bundle-macos.sh

# 3. Cerrar las apps abiertas (así guardan sus pestañas antes de salir)
for app in Cafetera MultiWorkIA; do
  if pgrep -x "$(echo "$app" | tr '[:upper:]' '[:lower:]')" >/dev/null 2>&1; then
    osascript -e "quit app \"$app\"" >/dev/null 2>&1 || true
  fi
done
sleep 2
pkill -x cafetera 2>/dev/null || true
pkill -x multiworkia 2>/dev/null || true

# 4. Desinstalar Cafetera e instalar MultiWorkIA
if [ -d /Applications/Cafetera.app ]; then
  rm -rf /Applications/Cafetera.app
  echo "🗑  Cafetera desinstalada (tu configuración pasa a MultiWorkIA al abrirla)."
fi
rm -rf /Applications/MultiWorkIA.app
cp -R target/MultiWorkIA.app /Applications/
echo "✅ MultiWorkIA instalada en /Applications"
open /Applications/MultiWorkIA.app
