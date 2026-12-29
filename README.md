# RAFK

[![CI](https://github.com/cpu-alt/RAFK/actions/workflows/ci.yml/badge.svg)](https://github.com/cpu-alt/RAFK/actions/workflows/ci.yml)

Anti-AFK Roblox pour **Windows, macOS et Linux** : lance ton jeu, pars, RAFK garde ta session en vie
(Roblox déconnecte après 20 min d'inactivité) et relance le jeu s'il plante.

Il ne touche pas au jeu : pas d'injection, pas de lecture mémoire. Il envoie
simplement des touches clavier à la fenêtre Roblox, comme tu le ferais.

## Compatibilité

| Système | Roblox | Ce qu'il faut savoir |
| --- | --- | --- |
| Windows 10 / 11 | officiel | rien à régler |
| macOS (Apple Silicon et Intel) | officiel | [une permission à donner](#macos) |
| Linux, X11 | [Sober](https://sober.vinegarhq.org) | rien à régler |
| Linux, Sway / Hyprland / niri… | Sober | rien à régler |
| Linux, GNOME / KDE en Wayland | Sober | [une commande à lancer une fois](#linux) |

Selon le système :

| | Windows | macOS | Linux X11 | Sway, Hyprland, niri… | GNOME / KDE Wayland |
| --- | --- | --- | --- | --- | --- |
| Actions, auto-rejoin, déconnexions, anti-veille | ✔ | ✔ | ✔ | ✔ | ✔ |
| Mode invisible | ✔ | ✘ | ✔ avec un compositeur | ✘ | ✔ avec un compositeur |
| Raccourci F8 | ✔ | ✔ | ✔ | [autrement](#dépannage) | [autrement](#dépannage) |
| Roblox figé détecté | ✔ | ✔ | ✘ | ✘ | ✘ |
| Icône de notification | ✔ | tableau de bord | tableau de bord | tableau de bord | tableau de bord |

Téléphones, consoles et ChromeOS : impossible, ces systèmes ne laissent aucun
programme envoyer des touches à un autre.

## Fonctionnalités

- **Actions variées** : saut, petit pas avant/arrière, rotation de caméra, zoom…
  tirées au hasard, à intervalle aléatoire.
- **Ne te dérange pas** : si tu utilises le PC, RAFK attend une pause de 3 s
  avant de prendre le focus, et ne force l'action qu'avant le kick. Si tu joues,
  il ne fait rien. Le focus revient ensuite sur ta fenêtre, et Roblox est
  re-minimisé s'il l'était.
- **Invisible** (`stealth`, Windows et Linux X11) : Roblox n'accepte les touches que s'il a le focus
  (testé : touches, molette et manette virtuelle envoyées en arrière-plan sont ignorées).
  RAFK le lui donne un instant, moins de 0,1 s sous Windows, et la fenêtre reste
  transparente pendant ce temps : pas de flash à l'écran. La durée réelle de la dernière
  action s'affiche dans les réglages.
- **Tableau de bord** : un petit panneau avec le compte à rebours de la prochaine action. Le
  tour complet de l'anneau, ce sont les 20 min avant le kick ; sa couleur change en pause ou
  si tu es déconnecté.
- **Icône dans la zone de notification** (Windows, la petite flèche de la barre
  des tâches) : clic gauche pour ouvrir le tableau de bord au-dessus
  de l'horloge, clic droit pour agir, mettre en pause ou quitter. L'icône ferme
  les yeux quand RAFK est en pause.
- **Multi-comptes** : gère toutes les fenêtres Roblox ouvertes.
- **Auto-rejoin** : si Roblox se ferme, crash ou se fige, RAFK nettoie les
  processus bloqués et relance le jeu (avec backoff 1 → 10 min).
- **Détection de déconnexion** : lit les logs Roblox pour repérer l'écran
  « Disconnected » (connexion perdue, kick pour inactivité…), te prévient et
  relance le jeu si `place_id` est réglé.
- **Anti-veille** : empêche le PC de s'endormir tant que RAFK tourne.
- **Pause/reprise** avec **F8**.
- **Notifications Discord** (démarrage, crash, relance, arrêt + stats).
- **Léger** : un seul fichier de 1 à 2 Mo, rien à installer, presque aucun calcul au repos.

## Installation

Télécharge le fichier de ton système sur la
[page des versions](https://github.com/cpu-alt/RAFK/releases/latest) :

| Système | Fichier | Pour lancer |
| --- | --- | --- |
| Windows 10 / 11 | `RAFK.exe` | double-clic |
| macOS | `RAFK-macos.zip` | ouvre le zip, puis double-clic sur `RAFK` |
| Linux (x86-64) | `RAFK-linux.tar.gz` | `tar xzf RAFK-linux.tar.gz && ./rafk` |

Le tableau de bord s'ouvre tout seul. Relancer RAFK alors qu'il tourne le rouvre
simplement. Pour arrêter : « Quit RAFK » (dans le menu de l'icône sous Windows, sur
le tableau de bord ailleurs) ou `rafk --quit`.

RAFK n'est pas signé, donc Windows et macOS peuvent avertir au premier lancement :

- **Windows** (« Windows a protégé votre ordinateur ») : *Informations complémentaires*, puis
  *Exécuter quand même*. Si le Contrôle intelligent des applications est actif, il bloque RAFK
  sans proposer ce choix.
- **macOS** : *Réglages Système > Confidentialité et sécurité*, puis *Ouvrir quand même*.

Tu préfères le compiler toi-même ? Avec [Rust](https://rustup.rs) :
`cargo install --git https://github.com/cpu-alt/RAFK.git`

### macOS

macOS demande une permission pour envoyer des touches : **Réglages Système >
Confidentialité et sécurité > Accessibilité**, active **Terminal** (c'est lui qui fait
tourner RAFK), puis relance RAFK.

### Linux

Roblox tourne sur Linux avec [Sober](https://sober.vinegarhq.org). Sous **GNOME ou KDE
en Wayland**, le bureau cache les fenêtres aux autres applications : fais passer Sober
par XWayland, une seule fois, puis relance-le.

```bash
flatpak override --user --nosocket=wayland --socket=x11 org.vinegarhq.Sober
```

Sur ces deux bureaux, si ta fenêtre est en Wayland natif, RAFK réduit Roblox après chaque
action pour te la rendre. Si le bureau demande à chaque fois d'autoriser le contrôle du
clavier, donne à RAFK son propre clavier virtuel, puis redémarre :

```bash
echo uinput | sudo tee /etc/modules-load.d/uinput.conf
echo 'KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess"' | sudo tee /etc/udev/rules.d/70-rafk-uinput.rules
```

## Utilisation

Dans un terminal, `rafk` désigne le fichier téléchargé (`.\RAFK.exe` sous Windows, `./RAFK`
sur macOS, `./rafk` sous Linux).

| Commande | Effet |
| --- | --- |
| `rafk` | anti-AFK sur les fenêtres Roblox ouvertes, et ouvre le tableau de bord |
| `rafk --place 920587237` | lance ce jeu, garde-le actif, relance si besoin |
| `rafk --list` | diagnostic : fenêtres Roblox détectées, réglages manquants |
| `rafk --once` | une seule action puis quitte (test) |
| `rafk -c autre.toml` | autre fichier de config |
| `rafk --pause` | met en pause / reprend le RAFK qui tourne |
| `rafk --quit` | arrête le RAFK qui tourne |
| `rafk --open` | avec d'autres options : ouvre aussi le tableau de bord |

L'ID du jeu est le nombre dans l'URL : `roblox.com/games/`**`920587237`**`/...`

Pour changer les réglages, clique sur « Settings » dans le tableau de bord : tout
s'applique et s'enregistre aussitôt. Pour que le jeu soit relancé tout seul, clique
sur « Current » pendant que tu y joues, ou colle son lien ou son ID dans « Game ».

Les options plus rares sont dans le fichier (App > « Open file »), chacune expliquée comme
dans [`config.example.toml`](config.example.toml) : enregistre-le, puis relance RAFK. Il
lit `config.toml` dans le dossier courant, sinon dans le sien : `%LOCALAPPDATA%\RAFK`
(Windows), `~/Library/Application Support/RAFK` (macOS) ou `~/.local/share/rafk` (Linux).
Son journal, `rafk.log`, est dans ce même dossier.

## Dépannage

- **« Aucune fenêtre Roblox trouvée » alors que Roblox tourne** : lance
  `rafk --list`, il dit ce qui manque. « Roblox sans fenêtre de jeu » est
  normal après avoir quitté un jeu : Roblox reste près de l'horloge. Si ton jeu devait
  s'ouvrir, le lancement est bloqué : ferme Roblox dans le Gestionnaire des tâches
  (RAFK le fait tout seul en mode `--place`).
- **Le raccourci F8 ne marche pas** : une autre appli l'utilise, change
  `pause_hotkey`. Sur Mac, F8 s'obtient souvent avec fn+F8. Sous Wayland, aucune
  application ne peut écouter tout le clavier : dans les réglages du bureau, associe un
  raccourci à la commande `rafk --pause`.

## Développement

```bash
cargo test
cargo run --example live    # vraies fenêtres, vraies touches : prend le focus ~30 s (demande Python)
```

La CI lance les deux sur Windows, macOS, X11, Sway, GNOME et KDE, avec une fausse
fenêtre Roblox, et fabrique les fichiers à télécharger. Un système = un module
(`windows.rs`, `mac.rs`, `linux.rs`), choisi dans `lib.rs`.

## Avertissement

Les outils anti-AFK sont tolérés en pratique mais vont techniquement contre
les conditions d'utilisation de Roblox. À utiliser en connaissance de cause.

## Licence

[MIT](LICENSE) © cpu-alt
