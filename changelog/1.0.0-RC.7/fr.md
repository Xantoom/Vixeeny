Septième version candidate de Vixeeny 1.0. Signalez tout ce qui ne va pas : Paramètres → À propos → Signaler un problème.

## Capture et encodage

- Capture de fenêtre (image et vidéo) : appuyez sur `Tab` en survolant une fenêtre pour basculer entre la fenêtre entière, son contenu (sans barre de titre) et la page web dans les navigateurs.
- Presets matériels plus légers pour le Replay et l'AV1 Équilibré sur NVIDIA, AMD et Intel, réduisant la charge du bloc encodeur GPU en jeu tout en gardant les coupes sans perte dans le replay.
- Encodage WebP sans perte par défaut plus rapide, et bascule automatique en PNG lorsqu'une longue capture défilante dépasse la taille maximale du format choisi.
- Correction de `Ctrl+A` en capture de zone lorsque Windows ne donnait pas le focus clavier immédiatement ou pendant un tracé.

## Paramètres et notifications

- Les dossiers d'enregistrement affichent désormais leur chemin complet, utilisent par défaut `Screens`, `Records` et `Replays`, proposent de déplacer les fichiers existants lors d'un changement et suppriment automatiquement l'ancien dossier s'il est vide.
- Ajout d'un réglage de durée d'affichage des notifications (1 à 10 secondes) et désactivation par défaut des notifications « Replay désactivé ».
- Correction des libellés tronqués dans les menus déroulants (encodeurs, presets, etc.).
- Icônes matérielles améliorées et agrandies dans l'onglet À propos (RAM, disque et GPU), et bouton d'ouverture du dossier des logs placé directement dans sa carte.
- La fenêtre des paramètres s'ouvre désormais toujours dans la zone visible sur les petits écrans et les forts facteurs de mise à l'échelle.

## Mises à jour et corrections

- Téléchargements des mises à jour beaucoup plus rapides via flux parallèles, nettoyage automatique des anciens fichiers résiduels et maintien du changelog affiché pendant la vérification et le téléchargement.
- Les mises à jour vérifient et désactivent automatiquement le raccourci Outil Capture de Windows sur `Impr. écran` si Vixeeny l'utilise.
- Durcissement sécurité (IPC, HTTPS obligatoire pour les mises à jour, chargement d'icônes, ouverture dans l'Explorateur) et corrections de bugs GPU/HDR/D2D et de fuites mémoire.
