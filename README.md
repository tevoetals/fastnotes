# Fast Notes

Notas rápidas para Linux/Wayland em Rust puro: sem GTK, sem Qt, sem GPU.
Abre em ~70 ms, usa ~15–25 MB de RAM (dois quadros da janela + fontes) e
0 % de CPU parado. Cada nota é um arquivo `.md` UTF-8 puro, renderizado ao
vivo como no Notion.

- **Wayland direto** (`smithay-client-toolkit`), renderização por software em `wl_shm`.
- **Texto** com `cosmic-text` (quebra de linha, seleção, emoji colorido, qualquer script),
  na fonte **Inter** (variável, incluída em `fonts/`, licença OFL).
- **Markdown ao vivo**: títulos, negrito/itálico/riscado/código, listas, checkboxes
  clicáveis, citações, separadores, tabelas alinhadas, blocos de código, links,
  toggles recolhíveis, colunas (até 4), imagens inline (PNG/JPEG/WebP) e menu `/`.
  Os marcadores (`**`, `#`, URL…) só aparecem na linha que está sendo editada.
- **Cor em qualquer trecho** com roda de cores (`Ctrl+Shift+C`): `{#ff8800 texto}`,
  até dentro de uma palavra. Sem bloquinhos: qualquer intervalo de caracteres.
- **Tema**: fundo `#000000`, texto `#ffffff` (tons são branco com transparência).
- **Fundo por nota** (`Ctrl+Shift+B`): qualquer cor hex, inclusive translúcida ou
  totalmente transparente (para gravar vídeo ou anotar por cima de imagens).
- **Abas** na barra superior; reabertas na próxima sessão.
- **Acentos e dead keys** via compose do xkbcommon (´ + a = á, ~ + o = õ, AltGr etc.).
- **Auto-save** 1,5 s depois da última tecla, ao perder o foco, ao trocar/fechar aba
  e ao sair (escrita atômica).
- **Clipboard** do sistema (Ctrl+C/X/V) e seleção primária (botão do meio).
- **Instância única**: chamar `fastnotes` de novo só traz a janela à frente.
- **Undo/redo** por palavra (Ctrl+Z / Ctrl+Shift+Z ou Ctrl+Y).

## Instalar

O Fast Notes roda em qualquer Linux com sessão **Wayland** (Plasma 6, GNOME,
Sway…). No Kubuntu 24.04 a sessão padrão é X11: na tela de login, escolha
**Plasma (Wayland)** no canto inferior esquerdo antes de digitar a senha.
Do Kubuntu 25.04 em diante o Wayland já é o padrão.

**Sem terminal nem compilação (Kubuntu, Ubuntu, Debian, Fedora, Arch…).**
Baixe `fastnotes-x86_64-linux.tar.gz` da
[última versão](https://github.com/tevoetals/fastnotes/releases/latest),
descompacte e rode o instalador. Não precisa de sudo nem de Rust:

```sh
tar xzf fastnotes-x86_64-linux.tar.gz
./fastnotes/install.sh
```

**Pela loja (Discover).** Abra <https://tevoetals.github.io/fastnotes> e
clique em **Instalar**; o app passa a se atualizar junto com os demais. No
Kubuntu/Ubuntu o Discover só instala Flatpak depois de:

```sh
sudo apt install flatpak plasma-discover-backend-flatpak   # e reinicie a sessão
```

**A partir do código** (`git clone`): o mesmo `./install.sh` decide sozinho.
Com Rust ≥ 1.85 ele compila otimizado para a sua CPU; sem Rust, ou com o Rust
antigo do apt (1.75, que não compila a edição 2024), ele baixa o binário
pronto da versão correspondente.

```sh
./install.sh             # automático
./install.sh --source    # força compilar (precisa de build-essential, pkg-config, libxkbcommon-dev)
./install.sh --binary    # força baixar o binário pronto
./install.sh --uninstall # remove (as notas ficam)
```

O binário pronto é compilado num Ubuntu 22.04 (glibc 2.35) e só depende de
`libxkbcommon0`, já presente em qualquer desktop KDE ou GNOME. Fontes: usa a
Inter incluída e a Noto do sistema onde quer que a distribuição a ponha.

Atalho global no KDE: Configurações do Sistema → Atalhos → Adicionar novo →
Comando ou script: `fastnotes`.

## Tutorial rápido

### Escrever e formatar

Selecione um trecho (Shift+setas ou arrastando o mouse) e aperte o atalho.
Sem seleção, o atalho insere os marcadores e deixa o cursor no meio. Apertar
de novo sobre um trecho já formatado remove a formatação.

| Atalho | Resultado | Markdown gerado |
|---|---|---|
| `Ctrl+B` | **negrito** | `**texto**` |
| `Ctrl+I` | *itálico* | `*texto*` |
| `Ctrl+Shift+S` | ~~riscado~~ | `~~texto~~` |
| `Ctrl+E` | `código` | `` `texto` `` |
| `Ctrl+K` | link | `[texto](https://)` (edite a URL) |
| `Ctrl+Shift+C` | cor: abre a roda de cores: clique e arraste ajusta, **OK**/`Enter` aplica, **0** remove, campo do hex editável (clique, cole, copie) | `{#ff8800 texto}` |
| `Ctrl+Shift+B` | fundo da nota: cor, opacidade, `T` transparente, **0** preto | (fora do `.md`) |

Os marcadores ficam visíveis só na linha onde está o cursor; nas outras
somem e o texto aparece formatado. Para ver o Markdown de uma linha, basta
levar o cursor até ela.

### Blocos (linha inteira)

Funcionam na linha do cursor ou em todas as linhas selecionadas. Apertar de
novo o mesmo atalho volta para texto normal.

| Atalho | Bloco | Markdown |
|---|---|---|
| `Ctrl+Shift+1` … `Ctrl+Shift+6` | Título 1 … 6 | `# `, `## `, … |
| `Ctrl+Shift+0` | Texto normal (remove prefixo) | |
| `Ctrl+Shift+8` | Lista com pontos | `- ` |
| `Ctrl+Shift+7` | Lista numerada | `1. ` (Enter continua a numeração) |
| `Ctrl+Shift+9` | Checkbox | `- [ ] ` |
| `Ctrl+Enter` | Marca/desmarca o checkbox da linha (cria um se não houver); num toggle, abre/fecha | `- [x] ` |
| `Ctrl+Shift+Q` | Citação | `> ` |
| `Ctrl+Shift+T` | Tabela 3×2 vazia abaixo da linha | `\| Coluna 1 \| …` |

Também dá para digitar direto: `- ` vira ponto, `1. ` numera, `- [ ] ` vira
checkbox (clique nele para marcar), `> ` cita, `---` numa linha vira
separador, três crases abrem/fecham um bloco de código.

**Divisor da tela inteira:** `___` (três sublinhados) é um divisor que vai
de uma margem à outra da janela, passando por cima das páginas ao lado, e não
só até o fim da página. `Ctrl+-` insere um abaixo da linha atual; numa linha
que já é divisor, `Ctrl+-` alterna entre `---` (largura da página) e `___`
(tela inteira). Em outros leitores de Markdown, `___` é um divisor comum.

- **Enter** no fim de um item continua a lista (ponto, número seguinte, checkbox).
- **Enter** num item vazio encerra a lista.
- **Tab / Shift+Tab** fora de tabela: indenta/desindenta (sub-itens).

### Menu `/`

Numa linha vazia (ou só com espaços) digite `/`: abre o menu de blocos. Continue
digitando para filtrar (`/tab`, `/col`, `/img`), `↑↓` escolhe, `Enter` aplica,
`Esc` fecha. Itens: Título 1–3, Texto normal, Lista, Lista numerada, Checkbox,
Timer, Evento, Toggle, Citação, Divisor, Divisor da tela inteira, Página ao
lado, Desenho, Tabela, 2/3/4 colunas, Imagem, Bloco de código.

### Toggles (conteúdo recolhível)

Uma linha começando com `▾ ` (aberto) ou `▸ ` (fechado); o conteúdo são as
linhas **recuadas** abaixo dela (2 espaços ou mais). Crie com `/toggle`.
`Enter` no fim da linha do toggle já entra recuado. Clique no triângulo ou use
`Ctrl+Enter` na linha para abrir/fechar. Fechado, as linhas recuadas somem e o
cursor pula por cima delas.

- **Colar dentro do toggle:** tudo que você colar continua dentro dele, mesmo
  com linhas em branco no meio (as linhas recebem o recuo do conteúdo).
- **Sair do toggle:** `Enter` numa linha vazia no fim do conteúdo volta para
  fora (como numa lista). Linha vazia no meio do conteúdo continua dentro.
- **Arrastar linhas para dentro (ou para fora):** passe o mouse numa linha e
  segure a alça `⠿` que aparece à esquerda. Uma barra azul mostra onde ela
  vai cair e com qual recuo. Logo abaixo do título de um toggle, ou entre
  linhas dele, a linha entra no toggle; no fim do conteúdo, solte com o mouse
  sobre o texto para ficar dentro, ou na margem esquerda para ficar fora.
  Arrastar o título leva o toggle inteiro. Funciona para qualquer linha de
  texto, lista ou tarefa; `Ctrl+Z` desfaz. **Clicar** na alça sem arrastar
  seleciona a linha (com o que estiver recuado sob ela) e abre o menu de
  ações ao lado.

No arquivo fica exatamente assim (legível em qualquer editor):

```markdown
▸ Título do toggle
  primeira linha escondida
  segunda linha escondida
```

### Colunas (até 4)

Crie com `/2 colunas`, `/3 colunas` ou `/4 colunas`, ou digite:

```markdown
:::
conteúdo da coluna 1
(quantas linhas quiser: listas, títulos, negrito…)
|||
conteúdo da coluna 2
:::
```

As colunas são desenhadas lado a lado com largura igual; a altura do bloco é a
da coluna mais alta. Você clica, arrasta e edita dentro de cada coluna. As
linhas `:::` e `|||` ficam invisíveis e o cursor nunca para nelas: as setas
andam em grade, como no Notion e nos editores ProseMirror (o "gap cursor"
pula posições sem texto).

- `→` no fim de uma coluna vai ao início da seguinte; no fim da última
  coluna abre uma linha nova na coluna 1 (a grade ganha uma "linha", como
  numa tabela). `←` no início de uma coluna volta ao fim da anterior; na
  coluna 1 sai para a linha acima do bloco.
- `↑` na primeira linha de qualquer coluna vai à linha acima do bloco; `↓` na
  última linha vai à linha abaixo. Chegando de cima ou de baixo, o cursor
  entra na primeira coluna.
- `Backspace` no início de uma célula e `Delete` no fim não fundem nada com
  `|||`/`:::`: só movem o cursor. Um bloco com todas as colunas vazias some
  inteiro com `Backspace`. `Ctrl+Shift+K` na única linha de uma coluna só a
  esvazia; `Alt+↑/↓` não cruzam as linhas estruturais.
- Uma coluna que ficou sem nenhuma linha (por edição externa, por exemplo)
  ganha uma linha vazia assim que o cursor entra nela.

**Largura das colunas pelo mouse.** Passe o mouse no divisor entre duas
colunas: o cursor vira `↔` e o divisor acende. Arraste para aproximar ou
afastar o texto; a coluna vizinha cede o espaço (mínimo de 48 px cada). A
borda direita do bloco também tem uma alça invisível: arrastada, alarga a
última coluna até a margem direita da janela, além da largura de leitura.
Duplo clique num divisor volta às colunas iguais. Cada arraste é um único
`Ctrl+Z`. As larguras ficam na linha de abertura, em porcentagem da largura
de leitura (a soma pode passar de 100 quando o bloco foi alargado):

```markdown
::: 30 70
coluna estreita
|||
coluna larga
:::
```

Tabelas dentro de colunas aparecem sem a grade.

### Imagens

- **Colar** (Ctrl+V) uma imagem do clipboard ou **arrastar** um arquivo
  PNG/JPEG/WebP para a janela: a imagem é convertida para WebP (sem perdas,
  no máximo 1600 px de largura), guardada em `~/.local/share/fastnotes/images/`
  e inserida **no ponto do cursor**, inclusive no meio de uma frase.
- A sintaxe é a de Markdown, `![alt](images/nome.webp)`, e pode aparecer
  várias vezes na mesma linha: texto, imagem, texto, imagem. O texto fica
  centrado verticalmente ao lado da imagem.
- **Selecionar:** clique na imagem. Ela ganha uma borda fina e o que você
  digitar sai logo depois dela; Backspace ou Delete apagam a imagem inteira.
  Para o cursor a imagem é um caractere só: as setas passam por cima dela.
- **Mover:** clique no miolo da imagem e arraste para outra linha (ou outro
  ponto da mesma linha). Enquanto o botão está apertado aparece uma prévia
  semitransparente e sem cor no destino; o texto só muda ao soltar, e Ctrl+Z
  desfaz o movimento num passo. Se a linha de origem ficar vazia, ela some.
- **Redimensionar:** qualquer borda (lados, topo, fundo ou cantos) muda o
  cursor para a seta de ajuste; arraste para aumentar ou diminuir, até a
  largura da janela ou o mínimo de 24 px, mantendo a proporção. A largura é
  gravada no arquivo como `![alt](caminho =300x)` (extensão usada por vários
  editores Markdown); sem `=Wx`, a imagem usa o tamanho natural limitado à
  largura disponível.
- O marcador fica sempre escondido quando a imagem existe; se o arquivo
  faltar, ele aparece para você corrigir o caminho. PNG, JPEG e WebP são
  decodificados em Rust puro. `/imagem` insere um marcador vazio para você
  preencher o caminho.

### Tabelas

Crie com `Ctrl+Shift+T` ou digite linhas começando com `|`:

```markdown
| Piloto | Equipe | Status |
|:-------|:------:|-------:|
| Norris | McLaren | Presente |
```

Na tela a tabela vira uma grade de células proporcionais, no estilo das
referências de design de tabelas (Few, Ström, NN/g, Tufte):

- **Largura da coluna pelo conteúdo** (célula mais larga + 12 px de cada lado),
  fonte do corpo com algarismos tabulares, sem monoespaçada.
- **Números à direita, texto à esquerda**, e o cabeçalho segue o alinhamento da
  coluna. Uma coluna é numérica quando todas as células preenchidas são números
  (aceita `R$`, `%`, `1.234,56`, sinais). `:---`, `:---:` e `---:` forçam
  esquerda, centro e direita.
- **Cabeçalho distinto** (semibold) com régua mais forte embaixo; entre as
  linhas, réguas suaves; sem linhas verticais nem zebra (menos tinta, mais
  dado).
- Se a tabela não cabe na medida, a fonte da tabela diminui (até ~55 %).
- `Tab` / `Shift+Tab` pulam entre células (o separador `|---|` é pulado);
  `Enter` cria uma linha nova (no cabeçalho, depois do separador); no fim da
  última célula, `Tab` também cria uma linha. Clique numa célula para editar.
- Formatação dentro das células funciona (`**negrito**`, `*itálico*`, cores);
  os marcadores só aparecem na célula com o cursor.
- No arquivo, as colunas continuam alinhadas por espaços (largura visível), o
  que mantém a tabela legível em qualquer editor.

### Cores

Selecione o trecho e aperte `Ctrl+Shift+C`: abre uma **roda de cores**. Passar
o mouse não muda nada: **clique e arraste** na roda (matiz e saturação) e depois
na barra ao lado (brilho), um ajuste de cada vez; a seleção já mostra a cor
como prévia. Para terminar, clique em **OK**, aperte `Enter` ou clique fora da
roda; **Cancelar** (ou `Esc`) desfaz tudo. `0` remove a cor da seleção. Sem
seleção, a cor vale para o que você digitar em seguida.

**Campo do hex:** ao lado da amostra fica o código da cor (`#4dabf7`), numa
caixa editável. Clique nela (ou aperte `#`) e o código fica todo selecionado:
digite por cima, apague com `Backspace` ou cole com `Ctrl+V` (aceita `#`,
maiúsculas, espaços e nomes como `azul`). `Ctrl+C` copia o código da cor
atual e `Ctrl+A` seleciona o campo. A roda acompanha assim que o código fica
válido.

No arquivo fica `{#rrggbb texto}`; os marcadores nunca aparecem na tela, só o
texto colorido. Pode envolver parte de uma palavra (`pal{#6ea8ff avr}a`) e
conter outros estilos (`{#55e07a **forte**}`). Nomes também são aceitos ao
digitar (`{vermelho texto}`, `{green text}`).

### Fundo da nota

Cada nota pode ter a sua cor de fundo; o padrão é preto. Aperte
`Ctrl+Shift+B` (ou "Fundo da nota…" no menu do botão direito): abre a roda de
cores com uma barra a mais, de **opacidade**. Como na cor do texto, clique e
arraste em cada controle; a janela inteira já mostra a prévia.

| Na roda do fundo | Faz |
|---|---|
| clicar e arrastar na roda / barra de brilho / barra de opacidade | escolhe a cor (prévia ao vivo) |
| campo do hex (clique, `#`, `Ctrl+V` / `Ctrl+C`) | cor exata: `#1e3a5f`, `#fff8dc`, `#00000080` (meio transparente), `#fff` |
| `T` | opacidade zero: **fundo totalmente transparente** |
| `0` | volta ao preto padrão |
| **OK**, `Enter` ou clicar fora / **Cancelar** ou `Esc` | aplica / cancela |

- **Transparente**: só o texto, as linhas e os ícones aparecem; o que está
  atrás da janela (vídeo, imagem, outra janela) fica visível. Útil para gravar
  tela e anotar em cima. O compositor (KWin, GNOME, Sway…) precisa estar com
  composição ligada, que é o normal no Wayland.
- **Fundo claro**: o texto e a interface viram tinta escura sozinhos (os cinzas
  do tema se invertem, inclusive traços brancos dos desenhos); cores escolhidas
  com `{#hex …}` ficam como estão.
- A cor fica em `~/.local/share/fastnotes/fundos` (`nota.md rrggbbaa`), fora do
  `.md`: o arquivo da nota continua Markdown puro.
- Quando nenhuma nota tem fundo transparente, a janela continua opaca (o
  compositor não precisa misturar nada, como antes).

### Emoji e símbolos

- `Ctrl+.` (ou `Ctrl+Shift+E`) abre o **seletor de emoji**: 1 906 emoji com
  nomes e palavras-chave em português e inglês (dados do Unicode/CLDR). Digite
  para filtrar (`cora`, `foguete`, `bandeira`, `rocket`), setas movem, `Enter`
  insere, `Esc` fecha; o mouse também seleciona e a roda rola.
- `Ctrl+,` (ou `Ctrl+Shift+I`) abre o **seletor de símbolos** ("alt codes"):
  setas, marcas (✓ ✗ ☐ ☑), formas, matemática, moedas, pontuação tipográfica,
  caixas e diversos, com busca por nome ou grupo (`seta`, `check`, `grau`,
  `caixa`).

### Movimento e edição rápida

**Enter × Shift+Enter (meio espaço).** `Enter` quebra a linha com a
distância normal (entrelinha 1.5). `Shift+Enter` faz uma **quebra curta**: a
linha seguinte fica 30 % mais perto (distância 1.05 em em vez de 1.5, as
letras quase se tocam), e a linha anterior não se move. Funciona em texto, listas (continua o item),
títulos, citações, toggles e depois de `---`; em tabela cria uma linha nova.
No arquivo é um `\` no fim da linha (quebra dura do CommonMark), que só
aparece na linha do cursor. Assim você agrupa por proximidade (Gestalt): quebra
curta para a mesma família, `Enter` para a família vizinha, linha em branco
para outra família.

| Tecla | Ação |
|---|---|
| `↑` na primeira linha / `↓` na última | Vai ao início / fim do texto |
| `Home` | Alterna entre o primeiro caractere da linha e a coluna 0; `End` vai ao fim |
| `Ctrl+↑` / `Ctrl+↓` | Início / fim do parágrafo |
| `Ctrl+←` / `Ctrl+→` | Palavra anterior / seguinte (com `Shift`, seleciona) |
| `Ctrl+Home` / `Ctrl+End` | Início / fim da nota |
| `PgUp` / `PgDn` | Uma tela acima / abaixo |
| `Shift` + qualquer movimento | Seleciona |
| `Alt+↑` / `Alt+↓` (ou `Ctrl+Shift+↑/↓`) | Move a linha para cima / baixo |
| `Ctrl+D` | Duplica a linha |
| `Ctrl+Shift+K` | Apaga a linha inteira |
| `Ctrl+Backspace` / `Ctrl+Delete` | Apaga a palavra anterior / seguinte |
| `Shift+Enter` | Quebra de linha simples (não continua listas) |
| `Esc` | Limpa a seleção; sem seleção, fecha o app |
| Duplo clique / triplo clique | Seleciona palavra / linha |

### Páginas lado a lado

A nota pode ter várias páginas lado a lado, cada uma com o próprio texto,
rolagem, desfazer e largura:

- **Criar:** o botão `+` à direita da última página, `Ctrl+Alt+N` (página
  nova logo depois da atual) ou `/página` no menu `/`.
- **Navegar:** clique numa página para escrever nela; a roda do mouse rola a
  página que está sob ele; `Shift+roda` ou o deslize horizontal do touchpad
  andam entre as páginas.
- **Atalhos de página:** `Alt+←` / `Alt+→` vão para a página anterior/seguinte
  e `Alt+1`…`Alt+9` direto para a página com esse número. O cursor vai para o
  fim da última linha escrita da página, e a página fica no meio da janela.
- **Barras de rolagem:** com mais de uma página que não cabe na janela,
  aparece uma barra embaixo para andar entre as páginas; quando o texto da
  página atual passa da altura da janela, aparece outra na direita. Arraste a
  barra ou clique no trilho para pular. Elas só aparecem quando há o que rolar.
- **Largura:** arraste a borda direita de uma página (o cursor vira a seta de
  ajuste): só aquela página muda, então cada página da mesma nota pode ter
  uma largura (mínimo de 20 em, ~37 caracteres). Duplo clique na borda volta
  ao padrão (38 em). As larguras ficam guardadas por nota em
  `~/.local/share/fastnotes/larguras`, fora do `.md`.
- **Apagar:** a lixeira no canto de cima da página (aparece na página atual
  ou sob o mouse) apaga a página: clique uma vez e ela fica vermelha pedindo
  confirmação, clique de novo para apagar. O texto da página vai para a
  lixeira das notas (`trash/`), e `Ctrl+Z` não traz de volta. A página 1 não
  tem lixeira. Numa página vazia, `Backspace` também a remove.
- No arquivo, as páginas ficam separadas por uma linha `<!-- página -->`
  (comentário HTML, invisível em outros leitores de Markdown).

### Menu do botão direito

Clique com o botão direito no texto (com ou sem seleção): abre uma caixa com
as ações possíveis e uma busca no topo. Digite para filtrar (sem acento,
qualquer ordem de palavras), escolha com ↑/↓ e Enter ou com o mouse; Esc ou
um clique fora fecham. Com seleção aparecem copiar, recortar, negrito,
itálico, tachado, código, link, cor, remover cor, MAIÚSCULAS, minúsculas e
Primeira Maiúscula; sempre aparecem colar, selecionar tudo, títulos, listas,
tarefa, citação, duplicar/apagar linha, emoji, divisor da tela inteira e
página ao lado. Clicar fora da seleção move o cursor antes de abrir o menu.

### Desenho (estilo Excalidraw)

`/desenho` (ou "Desenho" no menu do botão direito) cria um quadro de desenho
vetorial no meio da nota. Clique nele para editar: aparece a barra de
ferramentas no alto e, com algo selecionado, o painel de propriedades. Clique
fora, `Esc` (até sair) ou **Concluir** saem. A ferramenta escolhida continua
ativa depois de desenhar (a forma nova fica selecionada, com o painel), e na
próxima vez que você abrir um desenho ela já vem selecionada. `Q` alterna
essa trava. `Esc` vai um passo por vez: tira a seleção, volta para a Seleção
e, por fim, sai.

| Ferramenta | Atalho | |
|---|---|---|
| Seleção | `V` ou `1` | clique seleciona, `Shift` soma; arrastar no vazio faz caixa de seleção; arrastar move; alças redimensionam (`Shift` mantém a proporção) |
| Retângulo | `R` ou `2` | `Shift` faz quadrado |
| Losango | `D` ou `3` | |
| Elipse | `O` ou `4` | `Shift` faz círculo |
| Seta | `A` ou `5` | `Shift` trava em 45°; a ponta gruda numa forma e acompanha quando ela se move |
| Linha | `L` ou `6` | |
| Lápis | `P` ou `7` | traço livre |
| Texto | `T` ou `8` | clique e digite; `Esc` termina. Tamanho padrão: P |
| Triângulo | `G` ou `9` | |
| Borracha | `E` ou `0` | clique ou arraste sobre os elementos |

- **Rótulo:** duplo clique numa forma ou seta (ou `Enter` com ela
  selecionada) escreve o texto dentro dela, centralizado; duplo clique no
  vazio cria um texto solto.
- **Editando um texto:** `←`/`→` movem o cursor (`Ctrl`: por palavra),
  `↑`/`↓` trocam de linha, `Home`/`End` vão ao início/fim da linha, `Shift`
  com essas teclas seleciona, `Ctrl+A` seleciona o texto todo da caixa,
  `Delete` apaga para a frente e `Enter` quebra a linha.
- **Propriedades** (da seleção, e dos próximos elementos): cor do traço (8),
  fundo (nenhum + 8), padrão do fundo (hachura, cruzado, sólido), espessura
  (fina, média, grossa), traçado (contínuo, tracejado, pontilhado), cantos
  retos/arredondados (nas setas e linhas: reta ou curva pelos pontos), pontas
  de início e fim (nada, seta, triângulo, barra, ponto), tamanho do texto
  (P, M, G, GG) e opacidade.
- **Ações:** `Ctrl+D` duplica, `Delete` apaga, `Ctrl+A` seleciona tudo,
  setas movem 1 unidade (`Shift`: 10), `Ctrl+]`/`Ctrl+[` uma camada para
  frente/trás (com `Shift`, até o topo/fundo). Linhas e setas: arraste um
  ponto pela alça para mudá-lo.
- **Tamanho:** o quadro cresce sozinho para caber o que você desenha; a borda
  de baixo também arrasta a altura. A largura é a da página.
- **Desfazer:** cada ação é uma alteração da nota: `Ctrl+Z`/`Ctrl+Shift+Z`
  funcionam dentro e fora do desenho.
- A lixeira da barra apaga o desenho inteiro (desfazível).

No arquivo, o desenho é um bloco de código legível, um elemento por linha;
outros leitores de Markdown mostram o bloco como código:

````markdown
```desenho 320
ret 1 40 30 160 80 c=4dabf7 f=1f3b57 p=sol "Início"
eli 2 300 30 120 80
seta 3 200,70 300,70 de=1 para=2
```
````

Ainda não há: rotação, grupos, alinhar/distribuir, imagens dentro do
desenho, traço "feito à mão", zoom e rolagem dentro do quadro, exportar
PNG/SVG e colaboração.

### Agenda: timers, pausas e eventos

**Timer numa tarefa.** Escreva `⏱ 25m` numa tarefa (`- [ ] Escrever ⏱ 25m`)
ou use `/timer` (numa linha vazia cria `- [ ] ⏱ 25m` com o cursor no lugar
do nome; numa linha com texto, acrescenta o timer e seleciona a duração para
você trocar digitando). Durações: `25m`, `25min`, `25` (minutos), `1h`,
`1h30`, `90s`.

- **Clique no `⏱ 25m`** para iniciar; clique de novo para pausar e retomar.
  Rodando, ele vira uma pílula que se enche conforme o tempo passa, e o
  rodapé mostra a contagem (`⏱ 12:41 · Escrever`). Iniciar um timer pausa o
  que estava rodando na mesma nota. O item "Iniciar/pausar timer" do menu do
  botão direito faz o mesmo na linha do cursor.
- **Fila de cima para baixo:** quando um timer acaba, o próximo timer parado
  abaixo dele (na mesma página e depois nas seguintes) começa sozinho.
  Marcou a tarefa antes do fim? O timer para e o próximo já começa.
- **Tempo esgotado sem marcar:** a linha ganha `⚠️`, sai uma notificação no
  PC ("⏱ Tempo esgotado", com a próxima tarefa) e a fila segue. Para tentar
  de novo, clique no timer.
- **Auto-pomodoro:** a cada 1 h de timers seguidos, antes da próxima tarefa
  entra sozinha uma `- [ ] Descanse ⏱ 10m`, que roda como qualquer outra;
  terminada a pausa, a contagem recomeça.
- O estado fica no próprio texto, depois da duração, e só aparece na linha
  em edição: `▶14:32:10` (rodando, termina às 14:32:10), `⏸12:41` (pausado,
  faltam 12:41). Fechar o app não perde o timer: ao abrir de novo ele
  continua (ou já conta como esgotado).

**Eventos com data.** `📅 07/10 14:30` em qualquer linha (ou `/evento`, que
põe amanhã às 9h com a data selecionada). Formatos: `📅 2026-10-07 14:30`,
`📅 07/10/2026 14h30`, `📅 07/10 14h`, `📅 07/10` (sem hora: aviso às 9h).
Avisos: notificação no PC 10 minutos antes e na hora, e a mesma coisa no
Telegram (veja abaixo). Tarefa marcada (`- [x]`) não avisa. Cada aviso sai
uma vez só, mesmo com o app e o bot rodando juntos (marcas em
`~/.local/state/fastnotes/avisos`); um aviso perdido com o PC desligado
ainda sai até 30 minutos depois.

O app dá os avisos do PC enquanto está aberto; com o bot do Telegram ligado
(serviço do sistema, sobe com a sessão), eles saem mesmo com o app fechado.

### Notas e abas

- `Ctrl+Shift+N` duplica a nota atual numa aba nova (vira outro arquivo ao
  salvar), para começar uma variação sem mexer na original.

| Atalho | Ação |
|---|---|
| `Ctrl+N` / `Ctrl+T` | Nova nota (em nova aba) |
| `Ctrl+L` (ou `Ctrl+O`, `Ctrl+K`) | Lista/busca de notas (digite para filtrar, ↑↓ Enter) |
| `Ctrl+W` | Fechar aba (botão do meio na aba também fecha) |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` / `Ctrl+PgDn` / `Ctrl+PgUp` | Próxima / aba anterior |
| `Ctrl+1` … `Ctrl+9` | Ir para a aba N |
| `Ctrl+S` | Salvar agora (o auto-save já faz isso sozinho) |
| `Ctrl+Shift+D` | Mover nota para a lixeira (`trash/`, recuperável) |
| `Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` | Desfazer / refazer |
| `Ctrl+A/C/X/V` | Selecionar tudo, copiar, recortar, colar |
| `Ctrl+←/→`, `Ctrl+Backspace/Delete` | Mover/apagar por palavra |
| `Ctrl+=` / `Ctrl+Shift+-` / `Ctrl+0`, `Ctrl+roda`, `Ctrl+` `+`/`-` do teclado numérico | Zoom do texto |
| `Ctrl+-` | Divisor da tela inteira (`___`) |
| `Alt+←` / `Alt+→`, `Alt+1`…`9`, `Ctrl+Alt+N` | Página anterior / seguinte / número N (centraliza e vai à última linha escrita), página nova |
| `Esc` (sem seleção), `Ctrl+Q` | Sair (salva tudo antes) |

Mouse: clique, arraste, duplo clique (palavra), triplo (linha), roda para rolar,
clique no checkbox alterna, botão do meio cola a seleção primária, botão
direito abre o menu de ações.

O título da nota (na aba e na lista) é a primeira linha não vazia.

## Telegram: ver e editar as notas pelo celular

O programa `fastnotes-telegram` (instalado junto pelo `install.sh`) liga as
notas deste PC a um bot do Telegram que só responde a você.

**1. Crie o bot (2 minutos, no celular ou no Telegram Desktop).**

1. Abra uma conversa com [@BotFather](https://t.me/BotFather) e envie `/newbot`.
2. Escolha um nome (ex.: `Minhas Notas`) e um usuário terminado em `bot`
   (ex.: `tevo_notas_bot`).
3. O BotFather responde com o **token**, algo como
   `7123456789:AAH…`. É a senha do bot: quem a tem controla o bot.

**2. Ligue o bot a este PC.** Mande o token ao Claude nesta conversa, ou rode
você mesmo (assim o token não passa por nenhum chat):

```sh
fastnotes-telegram setup 7123456789:AAH…   # valida o token e mostra um link
fastnotes-telegram enable                  # serviço systemd de usuário, sobe com a sessão
```

**3. Pareie.** Abra o link `https://t.me/<seu_bot>?start=<código>` que o
`setup` mostrou e toque em **Iniciar**. O bot responde "Pareado!" e, dali em
diante, ignora qualquer outra pessoa que o encontre.

**Uso.** O teclado do bot tem **📒 Notas**, **➕ Nova nota** e **📅 Agenda**. O Telegram não
tem menu suspenso; a lista vem como botões, 8 notas por página, da mais
recente para a mais antiga. Tocando numa nota o bot mostra o texto num bloco
que se copia com um toque, com os botões:

- **✏️ Substituir**: o próximo texto que você mandar vira a nota inteira.
  Copie o bloco, cole, edite e envie.
- **➕ Acrescentar**: o próximo texto vai para o fim da nota.
- **📄 Arquivo .md**: a nota como arquivo. Notas longas (mais de 3500
  caracteres) já vêm assim; edite e mande o `.md` de volta.
- **🗑 Lixeira**: pede confirmação e move para a lixeira do Fast Notes.

Texto mandado sem contexto pergunta se vira nota nova ou se vai para o fim de
uma nota existente. `/cancelar` desiste de uma edição em andamento.

**Agenda e lembretes no celular.** **📅 Agenda** (ou `/agenda`) lista os
timers rodando e os eventos `📅` dos próximos 60 dias, de todas as notas. O
bot varre as notas a cada 20 s e manda "📅 Daqui a 10 minutos", "📅 Agora" e
"⏱ Tempo esgotado" no chat, e também como notificação no PC. Para marcar um
evento pelo celular, acrescente a uma nota uma linha como
`- Dentista 📅 07/10 14:30`.

**Markdown preservado.** O app do Telegram transforma `**negrito**`,
`*itálico*`, `` `código` ``, `~~riscado~~`, blocos ```` ``` ```` e links em
formatação e apaga os marcadores ao enviar; o bot recoloca os marcadores a
partir da formatação recebida, então a nota continua Markdown.

**Nada se perde.** Antes de substituir ou acrescentar, a versão anterior é
copiada para a lixeira (`trash/<nota>.antes-telegram-<data>.md`). O Fast Notes
observa a pasta de notas (inotify, sem custo em repouso): se a nota está
aberta e sem edição pendente, a aba recarrega na hora, mantendo o cursor. Se
você estava editando a mesma nota no PC, a sua versão vence e a que veio de
fora vai para a lixeira como `<nota>.conflito-<data>.md`, com aviso no rodapé.

**Comandos.**

```sh
fastnotes-telegram status    # bot, chat pareado e estado do serviço
fastnotes-telegram disable   # desliga e remove o serviço
```

O token e o chat pareado ficam em `~/.config/fastnotes/telegram.conf`
(permissão 600). Token vazado: envie `/revoke` ao BotFather e rode `setup` com
o novo. Se você usa a versão da loja (Flatpak), o bot encontra as notas em
`~/.var/app/io.github.tevoetals.fastnotes/` sozinho. O bot roda no PC:
com o PC desligado ele não responde.

**Teste local.** `FASTNOTES_TG_API=http://127.0.0.1:porta` aponta o bot para
um servidor falso da API do Telegram; foi assim que o fluxo inteiro (pareamento,
chat estranho ignorado, lista, substituir com negrito, acrescentar, nota nova
por texto e por arquivo, lixeira) e a recarga ao vivo no app foram testados.

## Onde ficam as notas

`~/.local/share/fastnotes/notes/*.md`. Nota apagada ou esvaziada vai para
`~/.local/share/fastnotes/trash/`. Mude o diretório com `FASTNOTES_DIR=/caminho`.
Cores de fundo por nota ficam em `~/.local/share/fastnotes/fundos`.
Os arquivos são Markdown comum: abrem em qualquer editor, Obsidian, Notion etc.

## Como funciona (referências)

- A renderização "ao vivo" segue a ideia do live preview do Obsidian/CodeMirror:
  os marcadores são substituídos por decorações e só reaparecem na linha do
  cursor ([atomic-editor](https://github.com/kenforthewin/atomic-editor) faz o
  mesmo em CodeMirror 6).
- A formatação de tabelas segue os formatadores clássicos (Prettier, extensões
  do VS Code): largura da coluna = célula mais larga, medindo a largura visível
  e respeitando `:---:`.
- Análise de Markdown própria, linha a linha (uma passada, sem alocações
  grandes), porque parsers completos como
  [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark) dão o
  intervalo do bloco inteiro e não dos marcadores.

## Sistema de espaçamento e tipografia

Todos os tamanhos vêm de um conjunto pequeno de constantes no início de
`src/main.rs` (`SP1…SP8`, `HEADING_SCALE`, `MEASURE_EM`, `HEADER_H`…), para
que a interface tenha um ritmo único. As regras e de onde vêm:

| Regra | Valor | Base |
|---|---|---|
| Grade de espaçamento | 4 px; espaços preferem múltiplos de 8 (8, 16, 24, 32) | Convenção dos design systems (Material, Carbon, Fluent, Polaris): múltiplos de 8 dividem exatamente as densidades 1×, 1.5×, 2× e 3× de tela, e a escala discreta força decisões consistentes ([Spec: 8-pt grid](https://spec.fm/specifics/8-pt-grid), [designsystems.com](https://www.designsystems.com/space-grids-and-layouts/)). A proximidade agrupa: elementos próximos são lidos como um grupo (lei da proximidade da Gestalt). |
| Escala tipográfica | 1.25 (terça maior): corpo 1, H3 1.25, H2 1.5625, H1 2.0 | Escalas modulares derivadas de intervalos musicais, por Bringhurst (*The Elements of Typographic Style*); a terça maior dá incrementos moderados, adequados a interfaces ([Spec: type scale](https://spec.fm/specifics/type-scale), [UX-Republic](https://www.ux-republic.com/en/practical-guide-to-creating-a-modular-scale-type-for-your-interfaces/)). |
| Tamanho do corpo | 16 px por padrão (`Ctrl+=`/`Ctrl+roda` ajustam, 10–40) | A leitura fluente cobre uma faixa ampla de tamanhos; a legibilidade e a compreensão na tela melhoram até ~18 pt ([Legge & Bigelow 2011](https://pubmed.ncbi.nlm.nih.gov/21828237/); [Rello et al. 2016](https://www.researchgate.net/publication/301935601_Make_It_Big_The_Effect_of_Font_Size_and_Line_Spacing_on_Online_Readability)). |
| Entrelinha | corpo 1.5; títulos 1.25; rótulos 1.35 | 1.5× dá leitura mais precisa e rápida que 1× na tela ([Ling & van Schaik 2007](https://www.sciencedirect.com/science/article/abs/pii/S0141938207000133)); Rello et al. recomendam não passar muito disso. Títulos curtos e grandes pedem entrelinha menor. |
| Medida (largura da coluna) | 38 em ≈ 70 caracteres por padrão, ajustável arrastando a borda da página (mín. 20 em); coluna alinhada à esquerda (tabelas podem ir até a margem direita na última página) | 55 caracteres por linha deram a melhor compreensão na tela ([Dyson & Haselgrove 2001](https://www.sciencedirect.com/science/article/abs/pii/S1071581901904586)); Bringhurst recomenda 45–75, Butterick 45–90 ([Practical Typography](https://practicaltypography.com/line-length.html)). |
| Tracking | fórmula do autor da Inter: `-0,0223 + 0,185·e^(−0,1745·tamanho)` em | [Inter dynamic metrics](https://d.rsms.me/inter-website/v3/dynmetrics/): ligeiramente mais aberto em tamanhos pequenos, mais fechado em títulos. |
| Alvos de clique | botões 32 px, linhas de lista 48 px, abas 32 px de altura, fechar aba 20 px com folga | WCAG 2.2 exige ≥ 24×24 px ([SC 2.5.8](https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html)); Apple e Material usam 44 pt / 48 dp para toque; Parhi, Karlson & Bederson mediram ~9 mm para o polegar ([2006](https://www.microsoft.com/en-us/research/wp-content/uploads/2006/01/parhi-mobileHCI06.pdf)). |
| Cantos | 6 / 8 / 12 px (item, botão ou aba, painel) | Raio cresce com o tamanho do componente (Material 3: pequeno 8, médio 12). |
| Rótulos da interface | 13 px; secundários 12 px; teclas 11 px | A Inter foi desenhada para 14 px na tela; 12–13 px mantêm legibilidade nos rótulos. |
| Tabelas | números à direita, texto à esquerda, cabeçalho semibold seguindo a coluna; só réguas horizontais; célula 12×6 px; algarismos tabulares | Few, *Show Me the Numbers* (números à direita, mesma fonte legível); [Ström, Design better data tables](https://mattstromawn.com/writing/tables/) (algarismos tabulares reforçam a grade, cabeçalho curto); [NN/g](https://www.nngroup.com/articles/data-tables/) e [Eleken](https://www.eleken.co/blog-posts/table-design-ux) (cabeçalho alinhado ao dado, distinto); Tufte, razão dado-tinta (sem grade vertical, réguas suaves); [UX Movement, Data Table UX](https://www.youtube.com/watch?v=IPH8R17w3vA) (borda suave, mais respiro, números alinhados). |
| Quebra curta | Shift+Enter = `\` no fim da linha: a linha perde 0.45 em e seus glifos descem 0.225 em no desenho, então só a distância até a próxima linha diminui (1.5 → 1.05, 30 % menos) | Lei da proximidade (Gestalt): elementos próximos são lidos como grupo; a folga de 0.5 em vira 0.25 em dentro do grupo. |

Margens: 32 px nas laterais do texto, 24 px acima; cabeçalho 48 px e rodapé
32 px; painel de notas 384 px de largura com busca de 40 px.

## Publicar uma versão (Flatpak)

O pacote da loja é o Flatpak `io.github.tevoetals.fastnotes`, servido pelo
repositório assinado em <https://tevoetals.github.io/fastnotes/repo> (branch
`gh-pages` deste repositório). Manifesto, fontes offline do cargo e o site
ficam em `flatpak/`; metadados em `data/` (desktop, AppStream, ícone,
captura). O build lê o código pela tag no GitHub e sem rede, por isso
`flatpak/cargo-sources.json` precisa acompanhar o `Cargo.lock`.

```sh
./release.sh 0.3.0 "O que mudou"   # versão, changelog, tag, build e publicação
```

O script atualiza `Cargo.toml` e o `metainfo.xml`, regenera as fontes do
cargo, faz commit e tag `vX.Y.Z`, envia ao GitHub, gera o pacote portátil
num contêiner Ubuntu 22.04 (`packaging/build-portable.sh`, precisa de
Docker) e o anexa a uma versão do GitHub, compila o Flatpak com
`org.flatpak.Builder`, assina os commits do ostree (chave `Fast Notes
Flatpak` no GPG local) e publica o repositório no GitHub Pages. Quem instalou
pelo Discover recebe a versão nova na próxima verificação de atualizações.
Se houver um clone do repositório do app no Flathub em
`~/Programs/flathub-io.github.tevoetals.fastnotes`, o manifesto também é
enviado para lá. Para testar o Flatpak localmente:

```sh
flatpak run org.flatpak.Builder --user --install --force-clean flatpak/build flatpak/io.github.tevoetals.fastnotes.yml
flatpak run io.github.tevoetals.fastnotes
```

## Depuração

- `FASTNOTES_TRACE=1` imprime o tempo de cada fase do startup e do primeiro quadro.
- `FASTNOTES_SNAPSHOT=quadro.ppm` grava o último quadro renderizado.
- `FASTNOTES_TEST_FIFO=/caminho/fifo` injeta eventos sintéticos (usado nos testes).
- `FASTNOTES_PROFILE=1` imprime, a cada 30 quadros, o tempo médio por fase
  (cabeçalho, shaping, glifos, rodapé, quadro inteiro, entrada de teclado…).

## Consumo de recursos

- **Memória:** ~10–15 MB parado numa janela de 1920×1050 com várias abas
  (o Monitor do Sistema mostra a soma: memória própria + quadros da janela +
  páginas de fontes lidas do disco). Imagens: só o tamanho (lido do cabeçalho,
  sem decodificar) e a cópia na largura em que aparecem; o original
  decodificado (4–6 MB por foto) só fica durante um redimensionamento, e as
  imagens de outras abas saem da memória ao trocar de aba. Depois de 3 s sem
  redesenhar a janela, o quadro que não está na tela, as páginas das fontes
  (a de emoji colorido passa de 7 MB depois do seletor) e a memória livre do
  alocador voltam para o sistema; tudo volta sozinho no próximo uso. O banco
  completo de fontes do sistema só é carregado se uma nota tiver caracteres
  fora das fontes curadas (CJK, árabe, hebraico…).
- **CPU:** zero parado. Cada tecla custa ~0,5 ms de layout e ~2–3 ms de
  desenho numa nota pesada (3 páginas, tabelas, colunas e imagens): só as
  linhas alteradas são analisadas e estilizadas de novo, e tabelas, colunas e
  faixas de imagem reaproveitam o texto já moldado. Vários eventos seguidos
  (teclas, mouse) viram um quadro só, desenhado ao fim do lote. O cursor pisca
  por 5 s depois da última tecla e depois para. O buffer é XRGB opaco, então
  o compositor não precisa misturar nada.
- **Timer rodando:** ~1 ms de CPU por segundo. A cada segundo só o rodapé
  (a contagem) é redesenhado e enviado ao compositor; a janela inteira só
  quando a pílula do timer cresce um pixel. Sem timer, o relógio da agenda
  acorda a cada 30 s e olha só as linhas que já têm evento.

## Limitações

- Só Wayland (sem X11) e sem IME (`text-input-v3`) por enquanto: métodos de
  entrada como fcitx/ibus não são usados; dead keys e AltGr funcionam.
- Escala de tela inteira (1×, 2×); escala fracionária ainda não.
- Células de tabela são de uma linha (Markdown não tem quebra dentro da célula).
- Toggles e colunas usam sintaxe própria (`▾`, `:::`, `|||`): em outros editores aparecem como texto simples.
