<p align="center">
  <img src="https://raw.githubusercontent.com/eltonfabricio10/bigtube/main/assets/banner.svg" alt="BigTube Banner" width="100%">
</p>

<p align="center">
  <a href="../README.md">English</a> · <b>Português (BR)</b> · <a href="README.es.md">Español</a> · <a href="README.fr.md">Français</a>
</p>

# 🎬 BigTube

> **O Downloader Multimídia Definitivo para Linux**

**BigTube** é uma aplicação desktop moderna, veloz e elegante, construída em **Rust** com **GTK4**, **Libadwaita** e **GStreamer**. Projetado para quem não aceita menos que a perfeição ao baixar conteúdos da internet, o BigTube transforma a complexidade do `yt-dlp` em uma ferramenta intuitiva e poderosa — um binário nativo e veloz.

---

## 📸 Capturas de Tela

#### 🔍 Gerenciador de Busca
<p align="center">
  <img src="screenshots/01-main.png" alt="BigTube — Gerenciador de Busca" width="80%">
</p>

#### 🎚️ Seletor de Formato &nbsp;·&nbsp; ⚙️ Configurações
<p align="center">
  <img src="screenshots/04-formats.png" alt="Seletor de qualidade de vídeo e áudio lado a lado" width="48%">
  &nbsp;
  <img src="screenshots/02-settings.png" alt="Configurações" width="48%">
</p>

#### 🔄 Conversor de Mídia &nbsp;·&nbsp; 💖 Doações
<p align="center">
  <img src="screenshots/03-converter.png" alt="Conversor de mídia integrado" width="48%">
  &nbsp;
  <img src="screenshots/05-donations.png" alt="Janela de Doações" width="30%">
</p>

---

## ✨ Funcionalidades

### 🔍 Busca & Descoberta
- **Busca integrada do YouTube** - Pesquise sem abrir o navegador, com filtro de tipo: **Vídeos**, **Ao vivo**, **Canais** ou **Playlists**
- **Busca nativa no YouTube Music** - Só música (sem podcasts), pela própria API do YouTube Music, filtrada por **Músicas**, **Álbuns**, **Artistas** ou **Playlists**; músicas entram como áudio e clipes como vídeo
- **Links Diretos** - Suporte a 400+ sites via URL
- **Abrir containers** - Abra um canal, álbum, artista ou playlist num modal com todos os vídeos/faixas, com **Play all**, **Download all** e modo de seleção pra baixar só os marcados
- **Playlists por link** - Cole um link de playlist do YouTube (`playlist?list=` ou `watch?v=...&list=`) e a busca lista até os primeiros 500 vídeos (limite para manter playlists muito grandes responsivas)
- **Sugestões de busca** - Histórico local mais autocomplete online enquanto você digita, com navegação completa pelo teclado (↑/↓ para mover, Enter para escolher, Esc para fechar)

### ⬇️ Downloads Avançados
| Recurso | Descrição |
|---------|-----------|
| **Qualidade de Vídeo** | 4K (2160p), 2K (1440p), 1080p, 720p, 480p, 360p, 240p, 144p |
| **Formatos de Áudio** | MP3, M4A, Opus, FLAC, WAV, AAC com extração de alta qualidade |
| **Metadados** | Incorporação automática de tags, álbum e artista |
| **Legendas** | Incorporar e/ou salvar como arquivo sidecar, manuais + auto-geradas — escolha modo e idiomas por vídeo direto no diálogo de formato (o padrão segue as Configurações) |
| **Agendamento** | Enfileire downloads para rodar mais tarde, uma vez só ou em agenda recorrente |
| **SponsorBlock** | Pula trechos de patrocínio no meio do vídeo — marca como capítulos ou remove do arquivo (usa a base do [SponsorBlock](https://sponsor.ajay.app/)) |
| **Concorrência** | Múltiplos downloads simultâneos com fragmentos paralelos configuráveis |
| **Retomada** | Continuar downloads interrompidos |

### 🔄 Conversor de Mídia
- Conversão de vídeo para vídeo (MP4, MKV, WebM)
- Extração e conversão de áudio (MP3, M4A, Opus, FLAC, WAV, AAC)
- Mesclagem multi-faixa de legendas: toda sidecar ao lado do arquivo (`video.srt`, `video.en.srt`, `video.pt-BR.vtt`…) é incorporada como faixa própria com etiqueta de idioma, com seletor por faixa quando houver mais de uma
- Fila de conversão em lote
- Progresso em tempo real com ETA
- Escrita segura: as conversões vão para um arquivo temporário oculto e só recebem o nome final quando terminam — uma queda ou cancelamento nunca deixa um "resultado" pela metade, e converter um arquivo para o próprio formato pergunta **Substituir / Manter os dois** (o original só é substituído após uma conversão bem-sucedida)

### 📺 Player Integrado
- Motor de reprodução **GStreamer** (nativo, integrado ao GTK4)
- Prévia leve de vídeo em 360p antes do download — pegue a qualidade cheia no **Baixar**
- Navegação de playlist (Prev / Play-Pause / **Stop** / Next), barra de busca (seek) e um controle de volume que ajusta o próprio fluxo do app no mixer do sistema (PulseAudio/PipeWire) — o **nível de volume é lembrado** entre as sessões
- O botão de alto-falante abre um popover com o **mudo** ao lado do slider (um só ícone na barra, sem alto-falantes duplicados), e o desenho dele acompanha o nível atual
- Um botão de **repetição** que alterna três modos: desligado (para no fim da fila), repetir tudo (repete a playlist em loop), repetir uma (toca de novo a faixa atual) — o modo também é lembrado
- Janela de vídeo destacável, com seus próprios controles sobre o vídeo, incluindo volume; **Espaço** alterna play/pause, **F11** alterna a tela cheia, **Esc** sai da tela cheia/fecha
- **Favoritos** — marque qualquer faixa com o coração nas linhas de resultados e playlists; abra a lista de favoritos pela barra do player para tocar, remover ou limpar os itens marcados

### ⌨️ Atalhos de Teclado
| Atalho | Ação |
|--------|------|
| **Ctrl+L** | Foca a caixa de busca |
| **Ctrl+1…4** | Alterna entre as abas principais |
| **Espaço** (janela de vídeo) | Play / pause |
| **F11** (janela de vídeo) | Alterna a tela cheia |
| **Esc** (janela de vídeo) | Sai da tela cheia, depois fecha |

### 🎨 Personalização de Aparência
| Modo | Descrição |
|------|-----------|
| **Tema** | Claro / Escuro / Seguir Sistema |
| **Cores** | 16 esquemas de cores (Default Blue, Modern Violet, Emerald Green, Sunburst Orange, Vibrant Rose, Nordic Cyan, Nordic Snow, Gruvbox Retro, Catppuccin Mocha, Dracula Dark, Tokyo Night, Rosé Pine, Solarized Dark, Monokai Pro, Cyberpunk Neon, BigTube Brand) |
| **Estilo** | Interface Glassmorphism moderna |

### 📊 Gerenciamento
- Histórico de downloads
- Histórico de conversões
- Histórico de buscas
- Downloads agendados
- Favoritos
- Opção de limpar dados automaticamente ao sair

---

## 🛠️ Tecnologias

| Tecnologia | Função |
|------------|--------|
| **Rust 2021** | Núcleo da aplicação (binário nativo) |
| **GTK4 + Libadwaita** | Interface nativa GNOME |
| **GStreamer** | Motor de reprodução |
| **yt-dlp** | Motor de download |
| **FFmpeg** | Conversão de mídia |
| **Cargo** | Build e gerenciamento de dependências |

> O projeto é um workspace Cargo com dois crates: **`bigtube-core`** (lógica/engine) e **`bigtube-gui`** (o binário único `bigtube`: sem argumentos abre a interface, `-d <url>` baixa sem janela).

---

## 🚀 Instalação

### Arch Linux (AUR) — recomendado
Pacote binário pré-compilado (`bigtube-bin`): instala rápido, **sem compilar nada** na sua máquina.
```bash
yay -S bigtube-bin
# ou
paru -S bigtube-bin
```

### Debian / Ubuntu (.deb)
Baixe o `.deb` da [última release](https://github.com/eltonfabricio10/bigtube/releases/latest) e instale (resolve as dependências automaticamente):
```bash
sudo apt install ./bigtube_*_amd64.deb
```
> Compilado no Ubuntu 24.04, então requer **Ubuntu 24.04+** ou **Debian 13+** (GTK ≥ 4.12, libadwaita ≥ 1.5).

### Fedora (.rpm)
Baixe o `.rpm` da [última release](https://github.com/eltonfabricio10/bigtube/releases/latest) e instale:
```bash
sudo dnf install ./bigtube-*.x86_64.rpm
```
> Compilado no Fedora 40 (requer **Fedora 40+**). O `ffmpeg` (extração de áudio/conversão) fica no [RPM Fusion](https://rpmfusion.org/) — habilite-o e rode `sudo dnf install ffmpeg` para esses recursos.

### AppImage (portátil, qualquer distro)
Baixe o `BigTube-*-x86_64.AppImage` da [última release](https://github.com/eltonfabricio10/bigtube/releases/latest), torne-o executável e rode:
```bash
chmod +x BigTube-*-x86_64.AppImage
./BigTube-*-x86_64.AppImage
```
> Empacota o GTK4/libadwaita e os plugins do GStreamer (incluindo o sink gtk4 do player), então roda em qualquer sistema x86_64 independente da versão do GTK da distro. `ffmpeg` e `yt-dlp` são usados em runtime se presentes; o app baixa o `yt-dlp` na própria pasta de dados no primeiro uso.
>
> **Observação:** o AppImage precisa de **glibc ≥ 2.41** (Debian 13+, Ubuntu 25.10+, Fedora 42+, ou uma distro rolling como Arch/openSUSE Tumbleweed). Em sistemas mais antigos, use os pacotes `.deb`/`.rpm`/AUR.

### Compilando do código-fonte (Cargo)
Requer o toolchain Rust (`rustup`) e as dependências de sistema listadas abaixo.
```bash
# Clone o repositório
git clone https://github.com/eltonfabricio10/bigtube.git
cd bigtube/rust

# Compile em modo release
cargo build --release --locked

# Os binários ficam em rust/target/release/
./target/release/bigtube          # interface gráfica
./target/release/bigtube --help   # modo headless (CLI)
```

Para instalar no sistema a partir do build local:
```bash
sudo install -Dm755 target/release/bigtube /usr/bin/bigtube
sudo install -Dm755 target/release/bigtube     /usr/bin/bigtube
sudo install -Dm644 ../assets/bigtube.svg /usr/share/icons/hicolor/scalable/apps/bigtube.svg
sudo install -d /usr/share/icons/hicolor/512x512/apps
sudo rsvg-convert -w 512 -h 512 ../assets/bigtube.svg -o /usr/share/icons/hicolor/512x512/apps/bigtube.png
sudo install -Dm644 packaging/io.github.eltonfabricio10.bigtube.desktop /usr/share/applications/io.github.eltonfabricio10.bigtube.desktop
```

---

## ⌨️ Linha de Comando

O BigTube oferece **dois binários**:

| Binário | Função |
|---------|--------|
| `bigtube` | Abre a interface gráfica |
| `bigtube` | Modo headless (download direto pelo terminal, sem GUI) |

### Interface gráfica
```bash
bigtube          # abre a janela do BigTube
```

### Modo headless (`bigtube`)
```bash
bigtube -d <URL> [opções]
```

| Opção | Descrição |
|-------|-----------|
| `-d, --download URL` | Baixa a URL direto pelo terminal, sem abrir a janela |
| `-o, --output DIR` | Pasta de destino apenas deste `--download` (padrão: pasta configurada; não altera a configuração da interface) |
| `--audio-only` | Com `--download`, extrai áudio em MP3 (tem precedência sobre `--format`) |
| `--format FMT` | Com `--download`, seletor de formato customizado do `yt-dlp -f` |
| `--ext EXT` | Com `--format`, o container/extensão de saída (padrão: `mp4`) — use p.ex. `m4a`/`opus` para seletores só de áudio |
| `--yt-dlp-version` | Mostra a versão do `yt-dlp` embutido |
| `--version` | Mostra a versão do BigTube |
| `--help` | Mostra ajuda |

### Exemplos
```bash
bigtube                                          # abre a GUI
bigtube -d https://youtube.com/watch?v=...       # download headless
bigtube -d <url> -o ~/Music --audio-only         # áudio MP3 headless
bigtube -d <url> --format "bestvideo+bestaudio"  # formato customizado
bigtube -d <url> --format bestaudio --ext m4a    # seletor só de áudio, extensão correta
```

---

## 📁 Estrutura de Diretórios

| Localização | Conteúdo |
|-------------|----------|
| `~/.config/bigtube/` | Configurações e históricos |
| `~/.config/bigtube/config.json` | Configurações do aplicativo |
| `~/.config/bigtube/history.json` | Histórico de downloads |
| `~/.config/bigtube/search_history.json` | Histórico de buscas |
| `~/.config/bigtube/converter_history.json` | Histórico de conversões |
| `~/.config/bigtube/scheduled_downloads.json` | Downloads agendados |
| `~/.config/bigtube/favorites.json` | Favoritos |
| `~/.local/share/bigtube/bin/` | Binários embutidos (`yt-dlp`, `deno`) |
| `~/.cache/bigtube/thumbnails/` | Cache de miniaturas |
| `~/Downloads/BigTube/` | Pasta padrão de downloads |
| `~/Downloads/BigTube/Converted/` | Pasta padrão de saída do conversor |

---

## ⚙️ Configurações Disponíveis

As preferências são salvas em `~/.config/bigtube/config.json`. Quando o arquivo não existe ou está corrompido, o BigTube recria a configuração com os valores padrão. Caminhos vazios ou opções desativadas simplesmente fazem o aplicativo usar o comportamento padrão.

> A página de configurações é organizada em grupos nesta ordem: **Aparência**, **Busca**, **Downloads**, **Desempenho**, **Pós-processamento**, **Legendas**, **Conversor de mídia**, **Rede e avançado**, **Sistema** e **Armazenamento**. As preferências do player (volume, modo de repetição) são ajustadas diretamente na barra do player e persistidas automaticamente.

### Aparência
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Tema da interface** | Seguir sistema | Define se a interface usa o tema do sistema, força tema claro ou força tema escuro. |
| **Esquema de cores** | Default Blue | Altera a paleta/acento visual da interface. Opções: Default Blue, Modern Violet, Emerald Green, Sunburst Orange, Vibrant Rose, Nordic Cyan, Nordic Snow, Gruvbox Retro, Catppuccin Mocha, Dracula Dark, Tokyo Night, Rosé Pine, Solarized Dark, Monokai Pro, Cyberpunk Neon e BigTube Brand. |

### Busca
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Salvar histórico de busca** | Ativado | Guarda localmente as pesquisas feitas em `search_history.json`, permitindo reutilizar consultas anteriores. |
| **Ativar sugestões de busca** | Ativado | Mostra sugestões enquanto você digita, usando o histórico local de buscas. Navegue com ↑/↓, escolha com Enter, feche com Esc. |
| **Sugestões online** | Ativado | Também busca completações de autocomplete online enquanto você digita (além do histórico local). |
| **Máximo de sugestões** | 10 | Define quantas sugestões podem aparecer por vez. Aceita valores de 1 a 50. |
| **Limpar histórico de busca** | Ação manual | Remove todas as entradas salvas do histórico de busca. Não apaga arquivos baixados. |
| **Máximo de resultados de busca** | 15 | Define quantos resultados o BigTube pede ao `yt-dlp` em buscas por texto. Aceita valores de 5 a 100. |

### Downloads
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Pasta de download** | `~/Downloads/BigTube/` | Define onde os arquivos baixados são salvos. O app cria a pasta quando necessário. |
| **Qualidade preferida** | Perguntar sempre | Define o formato padrão para novos downloads. Pode perguntar a cada download, baixar o melhor vídeo, escolher 4K, 2K, 1080p, 720p, 480p, 360p, 240p, 144p ou baixar somente áudio em MP3, M4A, Opus, FLAC, WAV ou AAC. |
| **Salvar histórico de downloads** | Ativado | Mantém um registro local dos downloads em `history.json`, usado pela tela de histórico/lista. |
| **Máximo de entradas no histórico** | 100 | Quantas entradas de download manter na lista. Aceita valores de 10 a 1000. |
| **Remover ao concluir** | Desativado | Remove automaticamente da lista os downloads finalizados. |
| **Remover ao cancelar** | Desativado | Remove automaticamente da lista os downloads cancelados. |

#### Opções de qualidade
| Opção | Explicação |
|-------|------------|
| **Perguntar sempre** | Mostra a escolha de qualidade/formato no momento do download. |
| **Best (MKV)** | Baixa a melhor combinação de vídeo e áudio disponível e mescla o resultado. |
| **4K, 2K, 1080p, 720p, 480p, 360p, 240p, 144p** | Prioriza vídeo MP4/AVC na resolução escolhida com áudio M4A; se não existir exatamente esse formato, o `yt-dlp` usa a melhor alternativa compatível definida no preset. |
| **Audio (MP3)** | Extrai somente o áudio, converte para MP3 com qualidade alta e tenta incorporar miniatura. |
| **Audio (M4A)** | Baixa somente áudio priorizando codec/container M4A. |
| **Audio (Opus / FLAC / WAV / AAC)** | Extrai somente o áudio e converte para o formato escolhido na maior qualidade. |

### Desempenho
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Downloads simultâneos** | 3 | Controla quantos vídeos podem baixar ao mesmo tempo. Aceita valores de 1 a 10. |
| **Fragmentos simultâneos** | 16 | Define quantos fragmentos paralelos o `yt-dlp` usa por download. Aceita valores de 1 a 16. Valores maiores podem acelerar downloads segmentados, mas também aumentam uso de rede. |
| **Limite de velocidade** | 0 KB/s | Limita a velocidade do download em KB/s. `0` significa sem limite. Aceita valores de 0 a 100000. |
| **Acelerar com aria2c** | Ativado | Usa o `aria2c` como downloader externo do `yt-dlp` para downloads mais rápidos com múltiplas conexões e retomáveis. Só entra em ação quando o `aria2c` está instalado; caso contrário, o download é normal. |

### Pós-processamento
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Adicionar metadados** | Desativado | Tenta incorporar artista, álbum, capa e outros metadados aos arquivos baixados. Requer `ffmpeg`; se ele não estiver instalado, o app ignora essa etapa. |
| **SponsorBlock** | Desligado | Pula trechos de patrocínio dentro do vídeo usando a base do SponsorBlock. "Marcar capítulos" adiciona marcadores (não destrutivo); "Remover segmentos" corta do arquivo. Requer `ffmpeg`. |
| **Comando de pós-processamento** | Vazio | Executa um comando após o download usando `yt-dlp --exec`. Use `{}` no comando para representar o arquivo baixado. |

### Legendas
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Legendas** | Off | Tratamento de legendas nos downloads: `Off`, `Embed` (incorporar) no arquivo, salvar como `File` separado (sidecar) ou `Both` (ambos). A incorporação requer `ffmpeg`. |
| **Idiomas** | `en,pt,es` | Lista de códigos de idioma de legenda separados por vírgula a buscar (ex.: `en,pt,es`). |
| **Incluir auto-geradas** | Ativado | Também busca legendas geradas por máquina (automáticas), não só as manuais. |

### Conversor de mídia
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Salvar na pasta de origem** | Desativado | Quando ativado, o arquivo convertido é salvo ao lado do arquivo original. |
| **Pasta de saída padrão** | `~/Downloads/BigTube/Converted/` | Define a pasta usada pelo conversor quando a opção de salvar na pasta de origem está desativada. |
| **Salvar histórico de conversões** | Ativado | Mantém um registro local das conversões em `converter_history.json`. |
| **Remover ao concluir** | Desativado | Remove automaticamente da lista as conversões finalizadas. |
| **Remover ao cancelar** | Desativado | Remove automaticamente da lista as conversões canceladas. |
| **Máximo de entradas no histórico** | 50 | Quantas entradas de conversão manter na lista. Aceita valores de 10 a 500. |

### Rede e avançado
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Arquivo de cookies** | Vazio | Usa um arquivo `cookies.txt` no formato Netscape com `yt-dlp --cookies`, útil para conteúdo que exige sessão autenticada. |
| **Cookies do navegador** | Nenhum | Importa cookies diretamente de um navegador detectado, como Firefox, Chrome, Chromium, Brave, Microsoft Edge, Vivaldi ou Opera, usando `yt-dlp --cookies-from-browser`. |
| **User-Agent** | Padrão do BigTube | Sobrescreve o User-Agent enviado ao `yt-dlp`. Se ficar vazio, o app usa um User-Agent seguro baseado em Chrome. Inclui presets para navegadores detectados. |
| **Proxy** | Vazio | Envia buscas, metadados, player e downloads pelo proxy informado. Aceita URLs `http`, `https`, `socks4`, `socks4a`, `socks5` e `socks5h`, por exemplo `socks5://127.0.0.1:1080`. |

### Sistema
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Versão atual / atualizar componentes** | Automático | Mostra a versão local do `yt-dlp` e permite atualizar os componentes baixados pelo app, como `yt-dlp` e `deno`, em `~/.local/share/bigtube/bin/`. A atualização roda numa janela de progresso com barra de download ao vivo. |
| **Verificar atualizações ao iniciar** | Ativado | Verifica se há componentes `yt-dlp`/`deno` mais novos quando o app inicia. Quando há atualização, o aviso traz um botão **Atualizar** que abre a janela de progresso na hora. |
| **Monitor da área de transferência** | Desativado | Detecta automaticamente links de vídeo copiados para a área de transferência enquanto o app está aberto. |
| **Notificações do sistema** | Ativado | Controla avisos do sistema para eventos e erros de download. |

### Armazenamento e privacidade
| Configuração | Padrão | Explicação |
|--------------|--------|------------|
| **Limpar dados ao sair** | Desativado | Ao fechar o app, limpa os históricos de downloads, buscas e conversões. A configuração do app é preservada. Quando ativada, as opções de salvar histórico ficam desabilitadas na interface. |
| **Salvar log de erros em arquivo** | Desativado | Mantém diagnósticos de avisos e erros em `$XDG_CONFIG_HOME/bigtube/bigtube.log` (por padrão, `~/.config/bigtube/bigtube.log`); credenciais e URLs são ocultadas. O arquivo é apagado após 24 horas e limitado a 5 MiB. |
| **Exportar backup** | Ação manual | Salva um backup completo — configurações mais os históricos de downloads, buscas e conversões, downloads agendados, cache de playlists e favoritos — em um único arquivo JSON. |
| **Importar backup** | Ação manual | Restaura todas as configurações e dados a partir de um arquivo de backup válido. |
| **Limpar todos os dados do app** | Ação manual | Apaga permanentemente todos os arquivos de dados (configurações, históricos de downloads/buscas/conversões, downloads agendados, favoritos, cache de playlists e a fila pendente do conversor), recria a configuração padrão e reinicia o aplicativo. |

### Chaves do `config.json`
| Chave | Valor padrão | Usada por |
|-------|--------------|-----------|
| `download_path` | `~/Downloads/BigTube/` | Pasta de download |
| `theme_mode` | `system` | Tema da interface |
| `theme_color` | `default` | Esquema de cores |
| `force_full_redraw` | `false` | Redesenha a janela inteira a cada quadro para contornar artefatos ao rolar (requer reinicialização; usa mais CPU/bateria) |
| `default_quality` | `ask` | Qualidade preferida |
| `max_concurrent_downloads` | `3` | Downloads simultâneos |
| `max_download_history` | `100` | Máx. de itens na lista de downloads |
| `max_converter_history` | `50` | Máx. de itens na lista do conversor |
| `add_metadata` | `false` | Metadados nos downloads |
| `embed_subtitles` | `false` | Flag legada de legendas (migrada para `subtitle_mode`) |
| `subtitle_mode` | `off` | Tratamento de legendas: `off`, `embed`, `file`, `both` |
| `subtitle_langs` | `en,pt,es` | Idiomas de legenda a buscar |
| `subtitle_auto` | `false` | Incluir legendas auto-geradas |
| `save_history` | `true` | Histórico de downloads |
| `save_search_history` | `true` | Histórico de busca |
| `enable_suggestions` | `true` | Sugestões de busca |
| `online_suggestions` | `true` | Sugestões de autocomplete online |
| `max_suggestions` | `10` | Quantidade de sugestões |
| `search_limit` | `15` | Quantidade de resultados de busca |
| `save_converter_history` | `true` | Histórico do conversor |
| `save_error_log` | `false` | Salva logs de diagnóstico sanitizados em `bigtube.log` |
| `auto_clear_finished` | `false` | Limpeza de históricos ao sair |
| `converter_path` | `~/Downloads/BigTube/Converted/` | Pasta de saída do conversor |
| `use_source_folder` | `false` | Conversor salvar na origem |
| `monitor_clipboard` | `false` | Monitor da área de transferência |
| `concurrent_fragments` | `16` | Fragmentos paralelos por download |
| `rate_limit` | `0` | Limite de velocidade em KB/s |
| `use_aria2c` | `false` | Usa o `aria2c` como downloader externo quando instalado |
| `system_notifications` | `true` | Notificações do sistema |
| `post_process_cmd` | `""` | Comando pós-download |
| `cookies_file` | `""` | Arquivo de cookies |
| `cookies_browser` | `""` | Cookies do navegador |
| `user_agent` | `""` | User-Agent customizado |
| `proxy` | `""` | Proxy |
| `sponsorblock_mode` | `off` | SponsorBlock: `off`, `mark`, `remove` |
| `sponsorblock_cats` | `sponsor,selfpromo,interaction` | Categorias do SponsorBlock a aplicar |
| `remove_on_complete` | `false` | Remover da lista os downloads finalizados |
| `remove_on_cancel` | `false` | Remover da lista os downloads cancelados |
| `converter_remove_on_complete` | `false` | Remover da lista as conversões finalizadas |
| `converter_remove_on_cancel` | `false` | Remover da lista as conversões canceladas |
| `check_updates_on_startup` | `true` | Verificar atualizações de `yt-dlp`/`deno` ao iniciar |
| `player_volume` | `1.0` | Volume do player (0.0–1.0), persistido da barra do player |
| `player_repeat` | `off` | Modo de repetição do player: `off`, `all`, `one` |

> Compatibilidade: configurações antigas com a chave `download_subtitles` são migradas automaticamente para `embed_subtitles`.

As buscas no YouTube solicitam metadados traduzidos conforme o idioma do sistema (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES` ou `LANG`). Um título traduzido só aparece quando o YouTube disponibiliza essa tradução para o vídeo.

### Variáveis de ambiente
| Variável | Efeito |
|----------|--------|
| `BIGTUBE_FULL_REDRAW=1` | Força o GSK a redesenhar a janela inteira a cada frame. Também é possível ativar essa opção em Aparência; pode aumentar o uso de CPU/bateria. |
| `GSK_RENDERER` | Variável padrão do GTK para escolher o renderizador (`gl`, `vulkan`, `cairo`, …); respeitada como está. |

---

## 📋 Dependências do Sistema

Tempo de execução (necessário para rodar o binário):

```bash
# Arch Linux
sudo pacman -S gtk4 libadwaita gstreamer gst-plugins-base gst-plugins-good \
               gst-plugins-bad gst-plugin-gtk4 gst-plugin-va yt-dlp
# opcional: ffmpeg (extração de áudio e conversão de mídia),
#           aria2 (downloads mais rápidos com múltiplas conexões)
sudo pacman -S ffmpeg aria2

# Ubuntu/Debian (22.04+)
sudo apt install libgtk-4-1 libadwaita-1-0 \
                 gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
                 gstreamer1.0-plugins-bad gstreamer1.0-gtk4 \
                 gstreamer1.0-vaapi va-driver-all yt-dlp ffmpeg aria2

# Fedora
sudo dnf install gtk4 libadwaita gstreamer1-plugins-base \
                 gstreamer1-plugins-good gstreamer1-plugins-bad-free \
                 gstreamer1-vaapi yt-dlp ffmpeg aria2
```

> O player integrado é uma **prévia leve em 360p** (stream progressivo, sólido)
> pra conferir o vídeo antes de baixar — para a qualidade cheia (até 4K), use o
> **Baixar**, que busca e mescla os streams de alta resolução num arquivo limpo.
> A **decodificação de vídeo por hardware** (`gst-plugin-va` / `gstreamer1.0-vaapi`
> + um driver VA-API como `intel-media-driver`) mantém a reprodução leve na CPU;
> os pacotes das distros acima já puxam isso automaticamente.

Para **compilar do código-fonte** adicione o toolchain Rust e os headers de desenvolvimento:

```bash
# Arch Linux
sudo pacman -S rustup gtk4 libadwaita gstreamer base-devel
rustup default stable
```

---

## 🤝 Contribuindo

Contribuições são bem-vindas! Sinta-se à vontade para:

1. Abrir uma **Issue** para reportar bugs ou sugerir funcionalidades
2. Enviar um **Pull Request** com melhorias
3. Ajudar com traduções

---

## 💖 Apoie o Projeto

Se o **BigTube** é útil para você, considere apoiar o desenvolvimento. Qualquer ajuda é muito bem-vinda! ❤️

[![GitHub Sponsors](https://img.shields.io/badge/GitHub-Sponsors-EA4AAA?logo=githubsponsors&logoColor=white)](https://github.com/sponsors/eltonfabricio10)

**PIX** (chave aleatória):

```
a30c24f3-490f-424b-93d3-f1181380bc30
```

> Dica: você também encontra essas opções dentro do app, em **Menu → Doações** (com QR Code do PIX e "Copia e Cola").

---

## ⚖️ Uso responsável

O BigTube é uma interface gráfica para o `yt-dlp`, uma ferramenta de uso geral. Ele existe para baixar e organizar conteúdo que você tem o direito de guardar: vídeos seus, material em domínio público, licenças abertas (como Creative Commons) ou conteúdo cujo autor autoriza o download.

O BigTube **não** quebra DRM, não pula paywall nem login e não redistribui conteúdo de ninguém. Baixar material protegido por direitos autorais sem permissão pode violar os termos de serviço da plataforma de origem e a legislação aplicável — essa decisão, e a responsabilidade por ela, é de quem usa. Respeite os criadores: quando um conteúdo é o trabalho de alguém, a melhor forma de apoiar é assisti-lo nos canais oficiais.

---

## 📄 Licença

Este projeto está sob a licença **MIT**. Veja o arquivo [LICENSE](LICENSE) para mais detalhes.

---

<p align="center">
  Desenvolvido com ❤️ por <a href="https://github.com/eltonfabricio10">eltonff</a>
</p>
