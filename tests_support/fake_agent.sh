#!/bin/bash
# Imita el ciclo de Claude Code: trabaja, pide aprobación, trabaja y termina.
printf '\033[2J\033[H⏺ Leyendo el proyecto…\n✻ Thinking… (3s · esc to interrupt)\n'
for i in 1 2 3 4; do sleep 0.5; printf '\r✻ Thinking… (%ss · esc to interrupt)' "$i"; done
printf '\033[2J\033[H⏺ Bash(cargo test)\n╭────────────────────────╮\n│ Do you want to proceed?\n│ ❯ 1. Yes\n│   2. No\n╰────────────────────────╯\n'
read -r answer
printf '\033[2J\033[H⏺ Ejecutando… (esc to interrupt)\n'
for i in 1 2 3 4; do sleep 0.5; printf '.'; done
printf '\033[2J\033[H⏺ Listo: 12 tests pasan.\n\n> \n'
sleep 30
