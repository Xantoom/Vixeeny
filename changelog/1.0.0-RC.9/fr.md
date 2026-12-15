Neuvième version candidate de Vixeeny 1.0. Signalez tout ce qui ne va pas : Paramètres → À propos → Signaler un problème.

## Replay et enregistrement

- Le replay détecte désormais les jeux fenêtrés (y compris les jeux listés derrière un anti-triche), met sur disque le tampon d'un jeu fermé pendant 5 minutes pour pouvoir encore l'enregistrer ou le recoller si le jeu redémarre, et ajoute une option multi-jeux.
- L'enregistrement respecte exactement la fréquence d'images affichée dans les paramètres, s'arrête proprement quand la fenêtre enregistrée se ferme et garde l'audio synchronisé après une pause précoce.

## Performances et mémoire

- Pic mémoire et copies GPU réduits dans la capture défilante (stockage contigu), l'enregistrement HDR (entrée GPU sans copie quand la texture est lisible par shader), l'encodage d'images/PNG HDR et le redimensionnement.
- Démarrage et vérification des mises à jour accélérés : chargement paresseux de la police Inter, cache du fond d'écran et de la typographie DirectWrite, lecture directe de `config.toml`, réutilisation du pool HTTP/TLS avec ETag et dialogues de fichiers Windows natifs.
- Correction de fuites de fenêtres et de VRAM à la fermeture des fenêtres Paramètres et Nouveautés.

## Corrections

- Capture défilante : correction de la saturation sur les écrans à haute fréquence, meilleure recherche d'assemblage large, fusion des aperçus en direct et fermeture garantie du panneau après capture.
- Éditeur et overlay : suppression des boutons de titre fantômes DWM, conservation du texte saisi au clic droit et des états de survol après un dialogue, sélection plus précise des ellipses, correction des poignées et de la fermeture du découpeur vidéo, et reprise des notifications après un reset GPU.
- Stabilité et mises à jour : redémarrage automatique jusqu'à 3 fois après un crash avant de proposer d'ouvrir le dossier de données, protection contre l'écrasement de paramètres d'une version plus récente, refus des mises à jour partiellement décompressées et correction du rollback d'une ancienne mise à jour.
