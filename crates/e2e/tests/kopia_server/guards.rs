//! Edits and objects that must be refused, by whoever is meant to refuse them.

use super::*;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kopiur_api::{RepositoryReplication, SnapshotReplication};
use kube::core::DynamicObject;

/// The acknowledgement of a changed `url`.
const ALLOW_URL: &str = "kopiur.home-operations.com/allow-server-url-change";

/// Which repository an object means must not change. The webhook refuses the switch, and
/// so does the API server itself, by the CRD's own rule, for clusters without the webhook.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn the_api_server_refuses_to_switch_between_direct_and_server() {
    let Some(scene) = Scene::new("sw").await else {
        return;
    };
    let direct =
        json!({ "spec": repository_json("x", fan_out::DIRECT_SUBPATH, json!({}))["spec"] });
    let backend = backend(scene.server(), KopiaLogin::OwnIdentity, "Login");
    let served = json!({ "spec": { "backend": backend } });
    let mut to_server = served.clone();
    to_server["spec"]["backend"]["filesystem"] = Value::Null;
    to_server["spec"]["encryption"] = Value::Null;
    to_server["spec"]["create"] = Value::Null;
    let mut to_direct = direct.clone();
    to_direct["spec"]["backend"]["kopiaServer"] = Value::Null;

    let webhook = [
        "denied the request",
        "spec.backend cannot change from",
        "create a new Repository",
    ];
    let ours = kube::core::ApiResource::erase::<Repository>(&());
    refuse_switches(
        &scene,
        &ours,
        [&direct, &served],
        [&to_server, &to_direct],
        &webhook,
    )
    .await;

    // The installed CRD again under a group no webhook is registered for.
    let copy = CrdCopy::install(&scene).await;
    let rule = ["spec.backend cannot change between direct storage and kopiaServer"];
    refuse_switches(
        &scene,
        &copy.resource,
        [&direct, &served],
        [&to_server, &to_direct],
        &rule,
    )
    .await;
    copy.remove().await;
}

/// Create an object from each of `from` and check that turning it into the matching one
/// of `into` is refused with all of `says`.
async fn refuse_switches(
    scene: &Scene,
    resource: &kube::core::ApiResource,
    from: [&Value; 2],
    into: [&Value; 2],
    says: &[&str],
) {
    let api: Api<DynamicObject> = Api::namespaced_with(scene.client(), E2E_NAMESPACE, resource);
    for (i, (from, into)) in from.into_iter().zip(into).enumerate() {
        let name = scene.name(&format!("switch-{i}"));
        let mut object = from.clone();
        object["apiVersion"] = resource.api_version.as_str().into();
        object["kind"] = resource.kind.as_str().into();
        object["metadata"] = json!({ "name": name, "namespace": E2E_NAMESPACE });
        // Nothing has to come of it, so the operator need not touch the storage.
        object["spec"]["suspend"] = true.into();
        let object: DynamicObject = cr(object);
        api.create(&PostParams::default(), &object)
            .await
            .expect("create");
        let edit = api
            .patch(&name, &PatchParams::default(), &Patch::Merge(into))
            .await;
        let refusal = edit.expect_err("the switch must be refused").to_string();
        assert_says(&refusal, says);
        api.delete(&name, &DeleteParams::default())
            .await
            .expect("delete");
    }
}

/// The cluster's `Repository` CRD, installed a second time in another group.
struct CrdCopy {
    crds: Api<CustomResourceDefinition>,
    name: String,
    resource: kube::core::ApiResource,
}

impl CrdCopy {
    async fn install(scene: &Scene) -> Self {
        let crds: Api<CustomResourceDefinition> = Api::all(scene.client());
        let ours = kube::core::ApiResource::erase::<Repository>(&());
        let mut resource = ours.clone();
        resource.group = format!("{}.example.com", scene.name("crd"));
        resource.api_version = format!("{}/{}", resource.group, resource.version);
        let installed = crds
            .get(&format!("{}.{}", ours.plural, ours.group))
            .await
            .expect("the installed CRD");
        let name = format!("{}.{}", resource.plural, resource.group);
        let mut copy = CustomResourceDefinition {
            spec: installed.spec,
            ..Default::default()
        };
        copy.metadata.name = Some(name.clone());
        copy.spec.group.clone_from(&resource.group);
        crds.create(&PostParams::default(), &copy)
            .await
            .expect("install the copy");
        let established = kube::runtime::wait::conditions::is_crd_established();
        let wait = kube::runtime::wait::await_condition(crds.clone(), &name, established);
        tokio::time::timeout(default_timeout(), wait)
            .await
            .expect("established in time")
            .expect("established");
        Self {
            crds,
            name,
            resource,
        }
    }

    async fn remove(self) {
        self.crds
            .delete(&self.name, &DeleteParams::default())
            .await
            .expect("remove the copy");
    }
}

/// Another address may lead to another repository, and kopia cannot tell.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_changed_url_needs_the_acknowledgement() {
    let Some(scene) = Scene::new("url").await else {
        return;
    };
    let (repo, policy) = (scene.name("repo"), scene.name("policy"));
    let login = KopiaLogin::OwnIdentity;
    let backend = backend(scene.server(), login, "Login");
    scene.ready_repository(&repo, backend, json!({})).await;
    scene.policy(&policy, &repo, json!({})).await;
    // Another address of the same server, where nobody answers yet.
    let address = SilentAddress::create(&scene).await;
    let moved = address.url();
    let edit = json!({ "spec": { "backend": { "kopiaServer": { "url": moved } } } });

    let refused = scene.merge::<Repository>(&repo, edit.clone()).await;
    let refusal = refused.expect_err("needs the annotation").to_string();
    assert_says(&refusal, &["denied the request", ALLOW_URL, &moved]);

    let mut wrong = edit.clone();
    wrong["metadata"] = json!({ "annotations": { ALLOW_URL: "https://elsewhere:51515" } });
    let refused = scene.merge::<Repository>(&repo, wrong).await;
    refused.expect_err("an acknowledgement of another URL does not count");

    let mut acknowledged = edit;
    acknowledged["metadata"] = json!({ "annotations": { ALLOW_URL: moved } });
    scene
        .merge::<Repository>(&repo, acknowledged)
        .await
        .expect("acknowledged");
    // Nothing may go to the new address before the repository itself has connected there.
    let backup = scene.name("backup");
    scene.start_backup(&backup, &policy, json!({})).await;
    let waiting = scene
        .message_of::<Snapshot>(&backup, "Ready", "RepositoryAccessInvalid")
        .await;
    assert_says(&waiting, &[&moved]);
    let job = scene.api::<Job>().get_opt(&backup).await;
    assert!(
        job.expect("look for the Job").is_none(),
        "started too early"
    );
    let api: Api<Repository> = scene.api();
    let unmoved = status_json(&api, &repo).await;
    assert_eq!(unmoved["uniqueId"], pin(consts::KOPIA_SERVER_URL).as_str());

    address.answer(&scene).await;
    wait_until(
        "the pin follows the acknowledged URL",
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(&api, &repo).await;
            let followed = status["uniqueId"] == pin(&moved).as_str();
            Ok((followed && status["phase"] == "Ready").then_some(()))
        },
    )
    .await
    .expect("moved");
    let id = scene.backed_up(&backup).await;
    assert_eq!(scene.on_server(&login_identity(login, &policy)).await, [id]);
}

/// Everything that needs the storage itself is refused when it is written, with the name
/// of the field. Dry runs: they go through admission and store nothing.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn what_needs_the_storage_is_refused_at_admission() {
    let Some(scene) = Scene::new("ref").await else {
        return;
    };
    let backend = backend(scene.server(), KopiaLogin::OwnIdentity, "Login");
    let mirror = json!({ "s3": { "bucket": "mirror", "region": "us-east-1" } });
    let password = json!({ "passwordSecretRef": { "name": consts::SECRET_FS_CREDS } });
    for (field, extra) in [
        ("spec.encryption", json!({ "encryption": password })),
        ("spec.create", json!({ "create": { "enabled": true } })),
        ("spec.parameters", json!({ "parameters": {} })),
        (
            "spec.seed",
            json!({ "seed": { "from": { "backend": mirror } } }),
        ),
        (
            "spec.maintenance.enabled: true",
            json!({ "maintenance": { "enabled": true } }),
        ),
        (
            "spec.moverDefaults.throttle",
            json!({ "moverDefaults": { "throttle": { "uploadBytesPerSecond": 1000 } } }),
        ),
        (
            "spec.health.indexBlobWarnThreshold",
            json!({ "health": { "indexBlobWarnThreshold": 500 } }),
        ),
        ("spec.server", json!({ "server": {} })),
    ] {
        let repository = server_repository(&scene.name("field"), backend.clone(), extra);
        let refusal = refused::<Repository>(&scene, repository).await;
        assert_says(
            &refusal,
            &[field, "does not work with spec.backend.kopiaServer"],
        );
    }

    let served = scene.name("served");
    scene.ready_repository(&served, backend, json!({})).await;
    let direct = fan_out::ready_direct_repository(&scene).await;
    let reference = |name: &str| json!({ "kind": "Repository", "name": name });
    let object = |kind: &str, spec: Value| {
        json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
                "metadata": { "name": scene.name("user"), "namespace": E2E_NAMESPACE },
                "spec": spec })
    };
    let hourly = json!({ "cron": "0 * * * *" });
    let through = "is reached through a kopia server";

    let maintenance = object(
        "Maintenance",
        json!({ "repository": reference(&served), "ownership": { "owner": "e2e" },
                "schedule": { "quick": hourly, "full": hourly } }),
    );
    assert_says(
        &refused::<Maintenance>(&scene, maintenance).await,
        &[through],
    );
    let mirrored = object(
        "RepositoryReplication",
        json!({ "sourceRef": reference(&served), "destination": mirror, "schedule": hourly }),
    );
    let refusal = refused::<RepositoryReplication>(&scene, mirrored).await;
    assert_says(&refusal, &[through]);
    for (from, to) in [(&served, &direct), (&direct, &served)] {
        let copied = object(
            "SnapshotReplication",
            json!({ "sourceRef": reference(from), "destinationRef": reference(to),
                    "schedule": hourly }),
        );
        let refusal = refused::<SnapshotReplication>(&scene, copied).await;
        assert_says(&refusal, &[through]);
    }

    // A pod in the other namespace would load a Secret of that name there, and send it to
    // whatever address the Repository's owner writes.
    let mut foreign = snapshot_policy_json("default", "x", "Repository", &served, json!({}));
    foreign["spec"]["repository"]["namespace"] = E2E_NAMESPACE.into();
    let refusal = refused::<SnapshotPolicy>(&scene, foreign).await;
    assert_says(
        &refusal,
        &["cannot be used from namespace default", "ClusterRepository"],
    );

    // One kopia identity for all policies has one limit for all policies.
    let limit = json!({ "upload": { "maxParallelSnapshots": 2 } });
    let policy = snapshot_policy_json(E2E_NAMESPACE, "x", "Repository", &served, limit);
    let refusal = refused::<SnapshotPolicy>(&scene, policy).await;
    assert_says(&refusal, &["spec.upload.maxParallelSnapshots"]);
}

/// Create `object` as a dry run and return why it was refused.
async fn refused<K>(scene: &Scene, object: Value) -> String
where
    K: Resource<Scope = NamespaceResourceScope>
        + Clone
        + Serialize
        + DeserializeOwned
        + std::fmt::Debug,
    K::DynamicType: Default,
{
    let what = object.to_string();
    let dry_run = PostParams {
        dry_run: true,
        ..PostParams::default()
    };
    let namespace = object["metadata"]["namespace"].as_str().expect("namespace");
    let api: Api<K> = Api::namespaced(scene.client(), namespace);
    let result = api.create(&dry_run, &cr(object.clone())).await;
    let refusal = match result {
        Ok(_) => panic!("accepted: {what}"),
        Err(e) => e.to_string(),
    };
    assert_says(&refusal, &["denied the request"]);
    refusal
}
