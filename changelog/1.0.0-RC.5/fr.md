Cinquième version candidate de Vixeeny 1.0. Signalez tout ce qui ne va pas : Paramètres → À propos → Signaler un problème.

## Paramètres

- Paramètres d'encodage par défaut affinés en image (JPEG 85, AVIF 75, effort JPEG XL 5), vidéo (meilleure netteté des profils Équilibré et Performances) et audio (192 kbit/s, AAC dans le MP4 pour la compatibilité Windows Media Player et logiciels de montage, Opus en MKV/WebM). Les configurations existantes ne migrent que les valeurs restées par défaut.
- Correction du vu-mètre micro en direct dans les Paramètres (Enregistrement et Replay) et réinitialisation complète des réglages masqués ou repliés.

## Interface

- Les captures épinglées conservent désormais leurs couleurs exactes et affichent une croix de fermeture placée autour de l'épingle au survol.
- Corrections de contraste en mode sombre, chevauchements en fenêtre étroite, textes tronqués, info-bulles et défilement dans l'éditeur vidéo, les Paramètres, la barre latérale, les notifications et l'éditeur de zone.
- Arrêt des redessins inutiles et du timer en arrière-plan lorsque le widget d'enregistrement est masqué ou que la souris bouge sans changer de cible.

## Performances

- Parallélisation des pipelines image, HDR, flou de fond et capture défilante, avec suppression des copies plein cadre inutiles (jusqu'à 66–100 Mo par image 4K HDR).
- Découplage de la capture audio et des écritures disque du chemin d'encodage en direct, et déport des écritures de notifications/épingles sur des threads dédiés.

## Corrections

- Correction d'une corruption concurrente des segments disque du replay sous Windows, de la reprise de capture défilante après un saut, de la pause avant la première image, du silence WASAPI sur paquets non datés et du nettoyage des hooks de fenêtres de jeu.
- Correction de plusieurs fuites de ressources (pools WinRT, `uxtheme.dll`, chargeur de police DirectWrite, fenêtres d'overlay) et d'une course d'accès sur l'état de mise à jour.
