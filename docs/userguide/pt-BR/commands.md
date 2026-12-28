# Comandos

Esta página lista os comandos do programa e os comandos da conversa. `hermes-rs --help` e `/help` mostram as mesmas informações para a sua versão.

## Comandos do programa

Escreva-os depois de `hermes-rs`.

### Conversa e tarefas

| Comando | Finalidade |
|---|---|
| sem comando | Abre a conversa |
| `chat -q "TEXT"` | Executa uma requisição e termina |
| `send` | Envia uma mensagem ao Telegram |
| `cron` | Executa tarefas agendadas: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Lista, exporta, renomeia e exclui conversas salvas |

### Configuração

| Comando | Finalidade |
|---|---|
| `setup` | Inicia o assistente de configuração |
| `auth` | Faz login e logout: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Mostra os modelos com o acesso e o preço |
| `config` | Mostra, verifica e altera configurações |
| `profile` | Lista, cria e troca perfis |
| `memory` | Conecta um serviço de memória: `setup`, `status`, `off` |

### Ferramentas e extensões

| Comando | Finalidade |
|---|---|
| `tools` | Ativa e desativa ferramentas |
| `skills` | Encontra, instala e verifica skills |
| `plugins` | Instala e atualiza plugins |
| `mcp` | Gerencia servidores MCP |

### Servidores

| Comando | Finalidade |
|---|---|
| `gateway` | Inicia, interrompe e reinicia o bot dos aplicativos de mensagens |
| `serve` | Inicia a API HTTP com o gateway e o agendador |
| `acp` | Conecta um editor |
| `cloud` | Executa agentes na nuvem |

### Manutenção

| Comando | Finalidade |
|---|---|
| `doctor` | Encontra problemas na configuração |
| `status` | Mostra o estado |
| `logs` | Mostra o log, `-f` o acompanha |
| `backup`, `import` | Salva as configurações e as restaura |
| `update`, `version`, `uninstall` | Atualiza, mostra a versão, remove o programa |
| `completion` | Exibe o script de autocompletar para o seu shell |

### Opções comuns

| Opção | Finalidade |
|---|---|
| `-c`, `--continue` | Abre a conversa mais recente |
| `--resume ID` | Abre uma conversa pelo id |
| `-m MODEL` | Seleciona o modelo |
| `-p NAME` | Seleciona o perfil |
| `-v` | Mostra mais detalhes |
| `--fullscreen` | Usa o modo de tela cheia |

## Comandos da conversa

Digite `/` para ver a lista. Enter executa o comando marcado.

### Conversa e histórico

| Comando | Finalidade |
|---|---|
| `/new`, `/clear` | Inicia uma nova conversa. No Telegram, `/clear` limpa a conversa atual, como faz o `/reset` |
| `/reset` | Limpa a conversa atual |
| `/retry` | Envia a última mensagem de novo |
| `/undo`, `/redo`, `/rewind` | Volta e avança nas mensagens |
| `/resume [ID]`, `/sessions` | Abre uma conversa salva |
| `/save`, `/load`, `/export [PATH]` | Salva, carrega e exporta a conversa |
| `/title`, `/history`, `/copy [N]` | Título, mensagens, cópia de uma resposta |

### Controle do trabalho

| Comando | Finalidade |
|---|---|
| `/stop [ID]` | Interrompe o trabalho ou um subagente |
| `/steer [ID] TEXT` | Corrige o agente ou um subagente durante o trabalho |
| `/queue TEXT` | Envia o texto depois do turno atual |
| `/background TEXT` | Inicia uma tarefa em segundo plano |
| `/agents` | Mostra os subagentes |
| `/restart` | Reinicia o programa com a mesma conversa |

### Planos, metas e honra

| Comando | Finalidade |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Trabalha com um [plano](plans-and-goals.md) |
| `/goal` | Trabalha com uma [meta](plans-and-goals.md#definir-uma-meta) |
| `/honor`, `/score`, `/study` | Mostra e altera a [pontuação e as lições](honor.md). `/score` é o mesmo que `/honor` |

### Arquivos e imagens

| Comando | Finalidade |
|---|---|
| `/cd [PATH]` | Mostra ou muda a pasta de trabalho |
| `/diff` | Mostra as alterações no Git |
| `/rollback [N]` | Restaura os arquivos dos últimos turnos |
| `/paste`, `/image PATH` | Anexa uma imagem |
| `/init [NOTES]` | Escreve o `AGENTS.md` |

### Modelo e contexto

| Comando | Finalidade |
|---|---|
| `/model [NAME]` | Mostra ou troca o modelo |
| `/reasoning` | Oculta ou mostra o raciocínio |
| `/usage` | Mostra os tokens, o custo e a cota |
| `/context`, `/compress` | Mostra o contexto ou o compacta |
| `/memory` | Mostra a memória do agente |
| `/personality` | Mostra ou troca a personalidade |

### Configurações e ferramentas

| Comando | Finalidade |
|---|---|
| `/config` | Mostra ou altera configurações |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Mostra o que está conectado |
| `/reload_mcp` | Lê de novo os servidores MCP nas configurações |
| `/verbose` | Oculta ou mostra as linhas de ferramentas |
| `/yolo` | Desativa ou ativa as perguntas sobre comandos perigosos |
| `/policy` | Gerencia políticas. Precisa de `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | Estado, ajuda, saída |

---

[Sumário](README.md) · A seguir: [Integrações](integrations.md)
