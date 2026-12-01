# hora-certa-pls

Overlay que fica por cima do relógio da barra de tarefas do Windows 10 e mostra a hora certa de São Paulo (UTC-3, sem horário de verão), com a mesma fonte e o mesmo fundo do relógio original.

## Usar

Baixe [`dist/RelogioSP.exe`](dist/RelogioSP.exe) e execute. Não precisa instalar nada.

- O ícone na bandeja tem **Iniciar com o Windows** e **Sair**.
- Os cliques passam direto pro relógio de verdade, então o calendário continua abrindo.
- A hora vem do UTC com −3h fixas, corrigida por NTP (`a.st1.ntp.br`, `pool.ntp.org`, `time.windows.com`) a cada 15 minutos.
- Some quando tem um app em tela cheia.

O exe não é assinado. Se o SmartScreen bloquear, clique em "Mais informações" e depois em "Executar assim mesmo".

## Limitações

- O calendário que abre ao clicar continua mostrando a hora do sistema.
- O −3 é fixo. Se o horário de verão voltar no Brasil, é preciso recompilar.

## Compilar

No Windows:

    cargo build --release

Do Linux, com [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild):

    cargo zigbuild --release --target x86_64-pc-windows-gnu
