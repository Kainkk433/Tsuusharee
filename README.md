# TsuuShare

Compartilhamento de tela em Rust, com salas permanentes, convite por token, login Google (Supabase) e interface no estilo Discord.

## O que ele faz

- **Salas**: crie uma sala e mande o **token de convite**. Para entrar, a pessoa só cola o token. A sala fica salva até o dono excluir. O dono pode gerar um token novo (o antigo para de funcionar). Quem não é dono pode sair da sala.
- **Compartilhar tela**: a tela inteira (qualquer monitor) ou **uma janela específica**, a 720p/1080p/1440p/nativa e 15/30/60 FPS.
- **Som**: pode transmitir com ou sem som. Com som ligado, aparece a **lista de apps que estão tocando áudio**, e você muta cada um **só na transmissão** (você continua ouvindo). Dá pra mudar ao vivo. Se você escolhe uma janela, por padrão vai só o áudio daquele app, como no Discord.
- **Assistir**: clique em quem está **AO VIVO**. Tem volume, tela cheia (duplo clique / Esc) e estatísticas de resolução, fps e Mbps.
- **Login com Google** usando OAuth + PKCE. A sessão fica salva e é renovada sozinha.

## Arquitetura (por que é leve)

| Parte | Tecnologia |
|---|---|
| UI | `egui`/`eframe` (Rust puro, renderiza na GPU) |
| Captura de vídeo | Windows Graphics Capture (`windows-capture`): copia sem fila e descarta quadros quando o encoder está ocupado, para manter a latência mínima |
| Conversão | BGRA → I420 paralela (`rayon`), com redimensionamento embutido |
| Vídeo | H.264 `openh264` no modo *ScreenContentRealTime*. **Codifica uma vez só** e a mesma trilha vai para todos os espectadores |
| Áudio por app | WASAPI *process loopback* (uma captura por app não mutado), mixer de 20 ms e Opus a 128 kbps |
| Transporte | WebRTC P2P (`webrtc-rs`) com NACK/PLI. Keyframe automático quando alguém entra ou perde pacotes |
| Sinalização e presença | Supabase Realtime (Broadcast + Presence) em **canal privado** protegido por RLS: só membros da sala entram |
| Dados | Postgres (Supabase) com RLS e RPCs `share_create_room`, `share_join_room`, `share_regenerate_token` |

Quando a tela fica parada, o WGC não gera quadros. Para quem acabou de entrar não ver tela preta, o último quadro é reenviado (como keyframe se alguém pedir).

## Configuração no Supabase (precisa ser feita uma vez no painel)

O banco já está criado no projeto `sfyjfoynnpecuzptzolm`: tabelas, RLS, RPCs e as políticas do Realtime. A referência está em `sql/schema.sql`.

Falta habilitar o Google, porque isso exige credenciais que só você tem:

1. **Google Cloud Console** → APIs e serviços → Credenciais → *Criar ID do cliente OAuth* (tipo **Aplicativo da Web**).
   - URI de redirecionamento autorizado: `https://sfyjfoynnpecuzptzolm.supabase.co/auth/v1/callback`
2. **Supabase** → Authentication → Sign In / Providers → **Google** → ativar e colar o *Client ID* e o *Client Secret*.
3. **Supabase** → Authentication → URL Configuration → **Redirect URLs** → adicionar:
   `http://127.0.0.1:47821/callback`

## Compilar (Windows 10 2004+ ou Windows 11)

Requisitos:
- Rust (toolchain MSVC): <https://rustup.rs>
- Visual Studio Build Tools com "Desenvolvimento para desktop com C++"
- **CMake** no PATH (para compilar a libopus): `winget install Kitware.CMake`

```powershell
cargo build --release
.\target\release\tsuushare.exe
```

No Linux e no macOS o app compila e **assiste** transmissões. **Transmitir** é só no Windows, porque a captura de janela e o áudio por app usam APIs do Windows.

## Variáveis de ambiente (opcionais)

| Variável | Uso |
|---|---|
| `TSUUSHARE_SUPABASE_URL` / `TSUUSHARE_SUPABASE_KEY` | usar outro projeto Supabase |
| `TSUUSHARE_TURN_URL` / `TSUUSHARE_TURN_USER` / `TSUUSHARE_TURN_PASS` | servidor TURN, para redes com NAT simétrico (ex.: 4G, faculdade) onde o P2P só com STUN falha |
| `RUST_LOG=tsuushare=debug` | logs detalhados (rode a versão debug para ver o console) |

## Estrutura

```
src/
  main.rs          inicialização
  config.rs        URL/chave do Supabase, STUN/TURN
  auth.rs          login Google (PKCE + servidor local de callback), refresh, sessão salva
  api.rs           REST: salas, membros, convite
  realtime.rs      cliente Supabase Realtime (Phoenix): broadcast + presence
  room.rs          ator da sala: presença, sinalização, peers WebRTC, transmitir/assistir
  rtc.rs           PeerConnection e trilhas H.264/Opus
  playback.rs      decodificação H.264 → textura, Opus → saída de áudio
  capture/
    convert.rs     BGRA → I420 paralelo (+ testes)
    win_video.rs   WGC + encoder H.264
    win_audio.rs   sessões de áudio, process loopback por app, mixer + Opus
  ui/
    theme.rs       paleta e componentes no estilo Discord
    mod.rs         telas, painéis e modais
sql/schema.sql     esquema do banco (já aplicado)
```

## Limites conhecidos

- A topologia é **malha**: quem transmite envia um fluxo para cada espectador. Funciona bem até uns 5–8 espectadores em 1080p60, dependendo do upload. Para mais gente seria preciso um SFU.
- O Opus exige 48 kHz. O áudio de cada app é convertido automaticamente pelo Windows (`autoconvert`).
