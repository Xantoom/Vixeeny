Dixième version candidate de Vixeeny 1.0. Signalez tout ce qui ne va pas : Paramètres → À propos → Signaler un problème.

## Mises à jour

- La vérification des mises à jour évite la redirection supplémentaire vers `latest.json` lorsque l'API GitHub contient déjà les signatures et les notes localisées, réduisant le délai de plusieurs secondes à moins d'une demi-seconde.
- La vérification et l'extraction des mises à jour utilisent des tampons de lecture de 256 Kio et synchronisent les fichiers extraits sur disque en parallèle plutôt qu'en série.
- Ajout d'une barre de progression indéterminée pendant la vérification ou l'attente des premiers octets du téléchargement pour indiquer immédiatement que l'action est en cours.

## Corrections

- Journal des changements : alignement des positions de défilement et des hauteurs de lignes sur des pixels entiers pour supprimer le tremblement vertical du texte lors du défilement fluide dans les Paramètres et la fenêtre Nouveautés.
