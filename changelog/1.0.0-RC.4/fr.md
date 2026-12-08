Quatrième version candidate de Vixeeny 1.0. Signalez tout ce qui ne va pas : Paramètres → À propos → Signaler un problème.

## Interface

- Les Paramètres, la capture défilante et les Nouveautés utilisent désormais un rendu natif Direct2D et DirectComposition, avec Mica Windows 11, couleur d'accentuation système en direct et mise à l'échelle par écran.
- Défilement fluide à la molette et léger cran aimanté sur les valeurs recommandées des curseurs dans les Paramètres.
- Nouvelle icône d'application assortie à la tuile graphite de la famille Xantoom.

## Performances

- Exécutable plus léger (~40 % plus petit, démarrage plus rapide, consommation mémoire réduite).
- Les images JPEG XL sont maintenant décodées via libjxl natif, et le périphérique GPU de capture libère immédiatement la mémoire inutilisée.
- Suppression des redessins inutiles au mouvement de la souris et des clics ignorés lors de clics rapides dans les Paramètres.
