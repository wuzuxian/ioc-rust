use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use spring_core::condition::{
    all, any, not, on_bean, on_missing_bean, on_profile, on_property, when,
};
use spring_core::{BeanDefinition, Config, Container};

fn counter_bean(name: &str, created: Arc<AtomicUsize>) -> BeanDefinition {
    let value = name.to_string();
    BeanDefinition::builder(name)
        .type_name(name)
        .factory(move |_| {
            created.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(value.clone()))
        })
        .build()
}

#[test]
fn property_condition_drops_the_bean() {
    let created = Arc::new(AtomicUsize::new(0));
    let definition = BeanDefinition::builder("cache")
        .type_name("Cache")
        .when(on_property("enable.cache").having_value("true"))
        .factory(move |_| Ok(Arc::new("cache".to_string())))
        .build();

    let config = Config::from_toml_str("[enable]\ncache = false\n").unwrap();
    let container = Container::new(config, vec![definition]).unwrap();

    assert!(!container.contains_definition("cache"));
    assert_eq!(container.skipped().len(), 1);
    assert_eq!(container.skipped()[0].name, "cache");
    assert!(container.skipped()[0].condition.contains("enable.cache"));
    assert_eq!(created.load(Ordering::SeqCst), 0);

    let error = container.get("cache").unwrap_err();
    assert!(error.to_string().contains("disabled"), "{error}");
    assert!(error.to_string().contains("enable.cache"), "{error}");

    let events = container.events().tail(50);
    assert!(
        events.iter().any(|event| event.kind == "bean_deleted"),
        "{events:?}"
    );
}

#[test]
fn property_value_condition_keeps_the_bean_when_it_matches() {
    let definition = BeanDefinition::builder("cache")
        .when(on_property("mode").having_value("redis"))
        .factory(|_| Ok(Arc::new("cache".to_string())))
        .build();

    let matching = Container::new(
        Config::from_toml_str("mode = \"redis\"\n").unwrap(),
        vec![definition.clone()],
    )
    .unwrap();
    assert!(matching.contains_definition("cache"));

    let other = Container::new(
        Config::from_toml_str("mode = \"memory\"\n").unwrap(),
        vec![definition],
    )
    .unwrap();
    assert!(!other.contains_definition("cache"));
}

#[test]
fn injecting_a_skipped_bean_fails_at_start_up() {
    let provider = BeanDefinition::builder("provider")
        .when(on_property("enable.provider"))
        .factory(|_| Ok(Arc::new(1u8)))
        .build();
    let consumer = BeanDefinition::builder("consumer")
        .dependencies(["provider"])
        .factory(|ctx| {
            ctx.require::<u8>("provider")?;
            Ok(Arc::new(2u8))
        })
        .build();

    let container = Container::new(Config::empty(), vec![provider, consumer]).unwrap();
    let error = container.refresh().unwrap_err();
    assert!(error.to_string().contains("disabled"), "{error}");
}

#[test]
fn bean_conditions_only_see_earlier_definitions() {
    let late = BeanDefinition::builder("late")
        .type_name("Late")
        .factory(|_| Ok(Arc::new(1u8)))
        .build();
    let early = BeanDefinition::builder("early")
        .type_name("Early")
        .when(on_bean("Late"))
        .factory(|_| Ok(Arc::new(2u8)))
        .build();

    let container = Container::new(Config::empty(), vec![early, late]).unwrap();
    assert!(
        container
            .skipped()
            .iter()
            .any(|skipped| skipped.name == "early"),
        "a condition must not see definitions registered after it"
    );
}

#[test]
fn profile_and_combinator_conditions_apply() {
    let config = Config::from_toml_str(
        "spring.profiles.active = \"dev,local\"\n[feature]\nenabled = true\n",
    )
    .unwrap();

    let dev_only = BeanDefinition::builder("devBean")
        .when(on_profile(["dev"]))
        .factory(|_| Ok(Arc::new(1u8)))
        .build();
    let prod_only = BeanDefinition::builder("prodBean")
        .when(on_profile(["prod"]))
        .factory(|_| Ok(Arc::new(2u8)))
        .build();
    let combined = BeanDefinition::builder("combined")
        .when_shared(all([
            when(on_property("feature.enabled")),
            when(on_missing_bean("prodBean")),
        ]))
        .factory(|_| Ok(Arc::new(3u8)))
        .build();
    let either = BeanDefinition::builder("either")
        .when_shared(any([
            when(on_profile(["prod"])),
            when(on_property("feature.enabled")),
        ]))
        .factory(|_| Ok(Arc::new(4u8)))
        .build();
    let negated = BeanDefinition::builder("negated")
        .when_shared(not(when(on_profile(["dev"]))))
        .factory(|_| Ok(Arc::new(5u8)))
        .build();

    let container =
        Container::new(config, vec![dev_only, prod_only, combined, either, negated]).unwrap();

    let kept: Vec<&str> = container
        .definitions()
        .iter()
        .map(|definition| definition.name.as_str())
        .collect();
    assert!(kept.contains(&"devBean"), "{kept:?}");
    assert!(!kept.contains(&"prodBean"), "{kept:?}");
    assert!(kept.contains(&"combined"), "{kept:?}");
    assert!(kept.contains(&"either"), "{kept:?}");
    assert!(!kept.contains(&"negated"), "{kept:?}");
}

#[test]
fn skipped_beans_are_never_created_but_their_names_still_resolve_for_nothing() {
    let created = Arc::new(AtomicUsize::new(0));
    let skipped = BeanDefinition::builder("unused")
        .when(on_property("enable.unused"))
        .factory({
            let created = created.clone();
            move |_| {
                created.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(1u8))
            }
        })
        .build();
    let kept = counter_bean("kept", created.clone());

    let container = Container::new(Config::empty(), vec![skipped, kept]).unwrap();
    container.refresh().unwrap();

    assert_eq!(created.load(Ordering::SeqCst), 1);
    assert!(container.definition("unused").is_err());
}
