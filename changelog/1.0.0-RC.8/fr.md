Huitième version candidate de Vixeeny 1.0. Signalez tout ce qui ne va pas : Paramètres → À propos → Signaler un problème.

## Corrections

- Les paramètres n'initialisent plus Direct3D 12 pour détecter les GPU intégrés : la détection matérielle interroge désormais WDDM directement via DXCore sans charger de pilote GPU user-mode, ce qui corrige les crashs dans des pilotes comme `amdxc64.dll` sur les PC multi-GPU (GPU dédié + iGPU).
- La détection des encodeurs matériels bascule désormais sur un processus isolé par GPU si un pilote plante ou ne répond plus, afin qu'un GPU secondaire ou un iGPU défaillant ne bloque jamais les GPU fonctionnels ni les encodeurs logiciels.
- Les crashs natifs de chaque processus Vixeeny (y compris les paramètres et les éditeurs) ainsi que les réglages invalides ou illisibles dans `config.toml` sont désormais enregistrés directement dans les fichiers de logs du jour, en plus du dump dans `crashes/`.
- Correction de la détection de mise à jour en arrière-plan lorsque `update.json` est formaté sur plusieurs lignes.
