# worktree-prune

[![Build](https://github.com/iltumio/worktree-prune/actions/workflows/build.yml/badge.svg)](https://github.com/iltumio/worktree-prune/actions/workflows/build.yml)

CLI Rust per eliminare i worktree Git e i relativi target Cargo esterni, con una TUI per selezionarli.

## Installazione

Richiede Rust/Cargo (verificato con Rust 1.95.0), Git e un linker C su Linux.

```sh
git clone https://github.com/iltumio/worktree-prune.git
cd worktree-prune
./install.sh
```

Lo script compila il checkout in modalità release con `Cargo.lock` e installa in `~/.local/bin`, senza `sudo`. Se trova un eseguibile diverso, ne conserva una copia `worktree-prune.bak.XXXXXX` prima di sostituirlo. Un errore di compilazione lascia intatta l'installazione precedente.

Per scegliere un'altra directory:

```sh
INSTALL_DIR="$HOME/bin" ./install.sh
```

La directory scelta deve essere nel `PATH`; lo script segnala se manca, senza modificare la configurazione della shell. Supporta `CARGO_TARGET_DIR` per la cache di compilazione. Per aggiornare, esegui `git pull --ff-only` nel clone e rilancia `./install.sh`.

## Uso

Esegui da qualsiasi cartella: per impostazione predefinita cerca ricorsivamente le repository Git nella cartella corrente e nelle sue sottocartelle, poi mostra tutte le loro worktree in un unico inventario. Usa `-C /percorso/cartella` per scegliere un’altra radice di ricerca. Le worktree registrate vengono incluse anche se si trovano fuori dalla cartella scandita; una stessa repository viene mostrata una sola volta.

La scansione include cartelle nascoste e repository annidate, riconosce repository bare e file `.git`, non segue symlink verso sottocartelle e non entra nei metadati `.git`. Le cartelle non leggibili vengono segnalate e saltate.

```sh
worktree-prune                         # apre la TUI
worktree-prune feature                 # anteprima, nessuna cancellazione
worktree-prune feature --yes           # elimina worktree e target non condiviso
worktree-prune --list                  # tutte le repository sotto la cartella corrente
worktree-prune -C ~/dev --list         # cerca ricorsivamente in ~/dev
worktree-prune -C ~/dev --targets      # ordina i target per dimensione apparente
worktree-prune --targets --btrfs       # ordina per spazio esclusivo su Btrfs
worktree-prune --clean-targets feature # anteprima della sola pulizia Cargo
worktree-prune feature --yes --delete-branch
worktree-prune --stale --force         # anteprima dei residui non registrati
worktree-prune --orphans --yes         # elimina target senza proprietario
```

Nella TUI usa le frecce o `j`/`k` per spostarti, **Spazio** per selezionare un elemento e `a` per selezionare o deselezionare tutti. Con **s** ordini per dimensione apparente del target, dal più grande al più piccolo. Premi di nuovo **s** per ripristinare l’ordine iniziale mantenendo la selezione. Premi **Invio** per vedere il piano. Il checkout principale e i worktree bloccati con `git worktree lock` sono protetti dalla rimozione.

**Se solo alcuni elementi sono pronti**, la TUI mostra quanti puoi elaborare (`ready`), quanti vengono rimandati (`deferred`) e il motivo per ciascuno. La stima dello spazio riguarda solo i target inclusi nel piano.

- Premi **`y`** per eseguire solo le azioni mostrate. La TUI aggiorna l’inventario e lascia selezionati gli elementi rimandati. Puoi riesaminarli con **Invio** o uscire con `q`. La selezione dura per la sessione corrente.
- Premi **`n`** o **Esc** per tornare alla selezione completa senza applicare il piano. Con `q` o **Ctrl+C** esci.

La TUI propone prima gli elementi gestibili senza privilegi aggiuntivi. Se restano solo casi problematici, mostra quali richiedono `FORCE`, `SUDO` o entrambi e chiede una nuova conferma. Se nessuna azione è possibile, la conferma è disabilitata.

**Worktree mancanti**. Dopo aver rimosso gli altri elementi, premi **Invio** sui worktree rimasti selezionati. Se Git li segnala come `prunable` e i percorsi sono assenti, la TUI propone **Unregister only**. Con **`y`** rimuovi solo le registrazioni elencate. Il programma usa `git worktree remove -- <percorso>` per ciascuna, senza `--force` o `sudo`. Branch, target Cargo e registrazioni non selezionate restano intatti. La CLI continua a bloccare i worktree mancanti anche con `--force`.

Conferma solo se le directory sono state eliminate definitivamente. Git scarta anche l’indice e i reflog del worktree. Prima di procedere, salva su un branch gli eventuali commit in detached HEAD che vuoi conservare. Se hai spostato un worktree o scollegato il disco che lo ospita, annulla con **Esc** e ripristina il percorso o usa `git worktree repair`.

Per liberare solo lo spazio di build, premi **`c`**: la barra superiore mostra **CLEAN TARGETS — keep worktrees**. Seleziona con **Spazio** (o `a`), premi **Invio** per vedere i percorsi e **`y`** per pulirli. Worktree, branch, modifiche locali e registrazioni Git restano intatti. Funziona anche sul checkout principale, sul worktree corrente e sui worktree bloccati o con commit locali; non serve `--force`. I target condivisi o non sicuri vengono rimandati. I permessi possono richiedere una conferma SUDO. Premi di nuovo `c` per tornare alla rimozione; il cambio modalità azzera la selezione.

### Individuare e pulire i target Cargo

`--targets` mostra i percorsi esistenti dal più grande al più piccolo, con branch e percorsi completi dei worktree. Raggruppa i percorsi identici, segnala quelli condivisi e include i residui e gli orfani delle repository trovate. Per gli orfani misura la directory che verrebbe rimossa da `--orphans`. Il report è di sola lettura e salta i controlli sullo stato dei file e dei commit.

Su Btrfs, se il compilatore usa una cache con reflink come `kache`, più directory possono condividere gli stessi dati. Con `--targets --btrfs` il programma esegue `btrfs filesystem du -s --raw` per ogni percorso e ordina per la colonna **EXCLUSIVE**. **TOTAL** include anche i dati condivisi. Lo spazio esclusivo aiuta a scegliere cosa pulire, ma compressione, snapshot e cancellazioni multiple possono cambiare il recupero effettivo. Questa opzione richiede `btrfs-progs` e target su Btrfs. Può essere più lenta della misura standard.

Per pulire uno o più target mantenendo checkout, branch e modifiche locali, passa a `--clean-targets` i **worktree** elencati nel report. Usa il percorso assoluto in caso di nomi uguali.

```sh
worktree-prune --clean-targets /percorso/worktree   # controlla il piano
worktree-prune --clean-targets /percorso/worktree --yes
```

La CLI richiede almeno un worktree registrato e blocca l’intero gruppo se un controllo fallisce. La pulizia usa le stesse protezioni della modalità `c` e rimuove soltanto il **target mostrato nell’inventario**, senza eseguire `cargo clean`. Usa la configurazione locale o il target esterno convenzionale. Se quest’ultimo manca e c’è una directory `target/` nel worktree, usa quella. Un `target/` locale con file tracciati da Git viene protetto. Non vengono cercati altri percorsi tramite configurazioni Cargo globali o variabili d’ambiente.

Tutte le opzioni dello script sono disponibili: `-n/--dry-run`, `-y/--yes`, `-f/--force`, `-s/--sudo`, `-q/--quiet`, `--keep-target`, `--delete-branch`, `--list`, `--stale`, `--orphans`. In aggiunta: `-C/--repo`, `--version`. Il comando senza argomenti apre la TUI; qualsiasi argomento o flag usa la CLI senza TUI. `--tui` non è necessario e non è accettato. Senza terminale, il comando senza argomenti suggerisce `--list`. Tra `--yes` e `--dry-run` prevale l'ultima opzione. `--keep-target` e `--orphans` sono incompatibili.

## Protezioni e differenze dallo script

- Nella CLI il dry-run è predefinito; i flag senza selezione mostrano l'elenco. Nella TUI nessuna cancellazione avviene prima della selezione e della conferma con `y` nella modale.
- Modifiche locali, file non tracciati e commit non raggiungibili da un branch remoto o da `main`/`master` impediscono la rimozione, salvo `--force`. I riferimenti remoti sono quelli locali: non viene eseguito un fetch automatico.
- Una vecchia PR merged non dimostra che la punta attuale del branch sia al sicuro. Il porting non interroga `gh`; anche uno squash merge può quindi richiedere `--force` dopo verifica manuale.
- I residui non registrati richiedono sempre `--force`: anche senza `.git` possono contenere file non salvati altrove. I cloni indipendenti non sono candidati.
- Checkout principale, worktree bloccati, directory di lavoro corrente e antenati restano protetti anche con `--force`. Per eliminare il worktree in cui ti trovi, spostati prima nel checkout principale.
- Nella CLI un errore nei controlli blocca **l'intero piano**. Dopo la conferma nella TUI, il programma ricontrolla le azioni approvate sull’inventario completo e si ferma se il piano cambia. Gli errori durante l'esecuzione interrompono le operazioni successive; le cancellazioni già completate non possono essere annullate.
- Durante la rimozione dei worktree, i target condivisi, sovrapposti ad altri worktree, fuori dalla base o appartenenti al checkout principale vengono conservati. Se un checkout contiene il target di un altro worktree, la rimozione del checkout è bloccata anche con `--force`. I percorsi sono risolti anche attraverso symlink e `..`. Il target `main` non viene raccolto come orfano.
- La base è `CARGO_TARGET_BASE_DIR`, oppure `/.cargo-targets/targets`. La chiave convenzionale è `<repo>/<id-git>/target`, con `main` per il checkout principale. Come `cargo-target-provision`, il programma ricava l’ID di ogni worktree registrato da `.git/worktrees`, anche in presenza di nomi uguali o checkout spostati. Per i checkout mancanti protegge anche il vecchio percorso basato sul nome. `[build].target-dir` ha precedenza sulla convenzione e `.cargo/config` su `.cargo/config.toml`.
- Un lock attivo su `.cargo-lock`, `.cargo-build-lock`, `.cargo-artifact-lock` o `.zyphe-build.lock` rilevato durante i controlli blocca la rimozione anche con `--sudo`. La semplice presenza dei file dopo una build è normale. Evita comunque build concorrenti, perché nuovi lock possono comparire dopo i controlli.
- Proprietà e permessi vengono controllati prima della rimozione. `--sudo` (o la conferma `SUDO` o `FORCE + SUDO` nella TUI) abilita `sudo rm` solo quando necessario. Non vengono rimossi worktree ancora registrati se Git rifiuta la rimozione. Non viene eseguito un `git worktree prune` globale su registrazioni estranee al piano.
- `--quiet` mantiene il comportamento per hook: output sintetico e stato 0 anche in caso di errore operativo. Gli errori di sintassi degli argomenti restano errori.

Il calcolo delle dimensioni con `du` avviene prima dell'apertura della TUI e può richiedere tempo per target molto grandi. Le dimensioni rappresentano byte apparenti, non una misura esatta dei blocchi liberati. Evita build o modifiche concorrenti durante una cancellazione.

## Compilazione e verifica

Richiede Linux/Unix, Rust con edition 2024, Git e `du`; `sudo` serve solo con l'opzione corrispondente. Sviluppato e verificato con Rust 1.95.0.

```sh
cargo build --release --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check
python3 tests/tui.py                    # test in pseudoterminale, dopo cargo build/test
```

I test usano esclusivamente repository temporanei. Coprono dry-run, cancellazione effettiva, branch, blocchi per dati locali, batch, target condivisi/esterni, symlink, residui, orfani, nomi ambigui, percorsi insoliti e ripristino del terminale.

`src/main.rs` gestisce gli argomenti, `src/prune.rs` l’inventario, il piano e la rimozione, `src/targets.rs` il report Cargo e `src/tui.rs` l’interfaccia. La CLI usa [clap](https://docs.rs/clap/latest/clap/) e la TUI [Ratatui](https://docs.rs/ratatui/latest/ratatui/) con Crossterm.

## CI e licenza

GitHub Actions esegue formattazione, Clippy, test CLI e TUI e build release Linux x86_64 su push e pull request, oppure manualmente. Il binario, README e licenza sono disponibili come archivio negli artifact del workflow.

Distribuito con [licenza MIT](LICENSE).

I controlli indipendenti (inventario delle repository, stato Git, dimensioni dei target e verifiche del piano) vengono eseguiti in parallelo con Rayon. Ordine delle righe e diagnostica restano stabili; le cancellazioni sono sequenziali e iniziano solo dopo tutti i controlli. Per limitare il parallelismo, usa ad esempio `WTP_THREADS=4 worktree-prune`.


## Configurazione

All’avvio viene letto il file utente `$XDG_CONFIG_HOME/worktree-prune/config.toml`, oppure `~/.config/worktree-prune/config.toml` quando `XDG_CONFIG_HOME` è assente, vuoto o relativo (convenzioni XDG). Il file è opzionale; non viene creato automaticamente.

```toml
# Numero di thread per i controlli paralleli (intero maggiore di zero).
threads = 4
```

Precedenza: `WTP_THREADS` → `threads` nel TOML → parallelismo disponibile del sistema. `RAYON_NUM_THREADS` non viene più usata. Un file malformato, una chiave sconosciuta o un numero di thread non valido vengono segnalati prima della scansione; `--help` e `--version` restano disponibili. Esempio pronto da copiare in `config.example.toml`.
